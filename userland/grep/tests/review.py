"""Run with python3 tests/review.py PATH_TO_GREP from the grep package."""
import os
from pathlib import Path
import pty
import select
import subprocess as sp
import sys
import tempfile
import time
import unittest

GREP = Path(sys.argv.pop(1)).resolve()


class Grep(unittest.TestCase):
    def timed_list(self, flags, pattern):
        data = (b"ordinary text " * 4 + b"without a hit\n") * 5000
        self.assertEqual(len(data), 350000)
        (self.root / "patterns").write_text("".join(
            pattern.format(i) + "\n" for i in range(500)))
        start = time.monotonic()
        self.check([flags, "-cf", "patterns"], data, b"0\n", 1)
        elapsed = time.monotonic() - start
        print(flags, f"{elapsed:.4f}s")
        self.assertLess(elapsed, 0.100)  # Release binary, including launch.

    def test_live_arms(self):
        self.timed_list("-E", "[a-z]+@host{:03}")

    def test_pending_matches(self):
        for pattern in ("[Ee]rror", r"([Ee])\1rror"):
            with self.subTest(pattern=pattern):
                start = time.monotonic()
                self.check(["-Eo", "-e", "user", "-e", pattern],
                           b"user," * 12000 + b"\n", b"user\n" * 12000)
                self.assertLess(time.monotonic() - start, 0.25)

    def test_binary_window(self):
        (self.root / "bin").write_bytes(b"x\n" * 48000 + b"\0")
        self.check(["-I", "x", "bin"], b"", b"", 1)

    def test_no_prefix(self):
        self.timed_list("-E", "[XYZ]needle{:03}")

    def test_pattern_list(self):
        for flags, suffix in [("-G", ""), ("-F", ""), ("-Ei", "[0-9]+"),
                              ("-Gw", ".*"), ("-Fx", "")]:
            with self.subTest(flags=flags):
                self.timed_list(flags, "needle{:03}" + suffix)

    def test_folded_byte_list(self):
        (self.root / "patterns").write_bytes(b"".join(
            b"nom%05d\xe9\n" % i for i in range(500)))
        data = b"caf\xe9 alpha beta zeta gamma caf\xe9 alpha\n" * 6500
        # The same key can end on a standalone byte or inside a scalar.
        start = time.monotonic()
        self.check(["-ciFf", "patterns"], data + b"NOM00007\xe9\nnom00008\xe9\x80\x80\n",
                   b"2\n")
        elapsed = time.monotonic() - start
        print("-Fi", f"{elapsed:.4f}s")
        self.assertLess(elapsed, 0.100)

    def test_only_valid_spans(self):
        data = b"caf\xe9 id=42\nplain id=7\n"
        for flags in ("-o", "-oI"):
            with self.subTest(flags=flags):
                self.check([flags, "id=[0-9]*"], data, b"id=42\nid=7\n")

    def test_partial_utf8_literal(self):
        data = "plain\nit’s\ncafé\ncopy ©\n".encode()
        # The guest suite supplies these bytes via -f. Exercise argv too.
        self.check(["-c", b"^caf\xc3"], data, b"1\n")
        self.check(["-Fic", b"CAF\xc3"], data, b"1\n")
        self.check(["-n", b"\xe2\x80"], data, "2:it’s\n".encode())
        self.check(["-nF", b"\xa9"], data, "3:café\n4:copy ©\n".encode())
        self.check(["-aEbo", "-e", b"\xc3", "-e", "[x]"], "éx\n".encode(),
                   b"0:\xc3\n2:x\n")

    def test_folded_fragment_start(self):
        data = "café\nplain\nvidéo\n".encode()
        self.check(["-vi", b"\xa9"], data, data)
        self.check(["-Fic", b"\xa9"], data + b"\xa9\n", b"1\n")
        self.check(["-ic", b"\xa9$"], data, b"0\n", 1)
        self.check(["-aEio", b"F\xc3|\xa9"], data, b"f\xc3\n")

    def test_mixed_backref_budget(self):
        data = b"aaa\n" + b"abcd " * 400000 + b"aaa\nbbb\n"
        self.check(["-Ec", "-e", r"(\w)\1\1", "-e", "[0-9]+ms", "-e", "err.*"],
                   data, b"3\n")

    def test_union(self):
        self.check(["-Ewo", "-e", "cat\ncat-d", "-e", "(a)\\1", "-e", "(b)\\1"],
                   b"cat-dog aa bb ab\n", b"cat\naa\nbb\n")
        self.check(["-Eo", "-e", "he\nshe", "-e", "she[rl]+", "-e", "[0-9]+"],
                   b"usher 42\n", b"sher\n42\n")
        self.check(["-aFibo", "-e", b"\xffK\nabc"], b"x\xff\xe2\x84\xaa\n", b"1:\xff\xe2\x84\xaa\n")

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir=".")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def check(self, args, data, out, status=0, err=b""):
        p = sp.run([GREP, *args], cwd=self.root, input=data, capture_output=True)
        self.assertEqual((p.returncode, p.stdout, p.stderr), (status, out, err))

    def test_output_alias(self):
        path = self.root / "data"
        path.write_bytes(b"cat\n")
        os.link(path, self.root / "alias")
        with path.open("ab") as out:
            # Bound the old implementation even if it reads its own writes.
            p = sp.run([GREP, "-m2", "cat", "alias"], cwd=self.root,
                       stdout=out, stderr=sp.PIPE)
        self.assertEqual((p.returncode, path.read_bytes()), (2, b"cat\n"))
        self.assertIn(b"alias: input file is also the output", p.stderr)

    def test_nul_ends_record_before_eof(self):
        with sp.Popen([GREP, "-q", "cat"], stdin=sp.PIPE) as p:
            try:
                p.stdin.write(b"\0" * 16384 + b"cat\0")
                p.stdin.flush()
                self.assertEqual(p.wait(timeout=2), 0)
            finally:
                p.stdin.close()

    def test_terminal(self):
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        with sp.Popen([GREP, "hit"], stdin=sp.PIPE, stdout=slave) as p:
            p.stdin.write(b"hit one\nmiss\n")
            p.stdin.flush()
            self.assertTrue(select.select([master], [], [], 2)[0])
            self.assertEqual(os.read(master, 128).strip(), b"hit one")

    def test_bad_encoding(self):
        data = b"\xe9\ncat two\ncat \xe9\ncat three\n"
        out = b"cat two\ncat three\n"
        err = b"grep: (standard input): binary file matches\n"
        self.check(["-C1", "cat"], data, out, err=err)
        self.check(["-I", "cat"], data, out)
        self.check(["-B1", "two"], data, b"cat two\n", err=err)

    def test_record_boundaries(self):
        for pat, data in [(r"^ dog", b"\xe9 dog"), ("^$", b"\xe9"), ("a$", b"a\xe9b")]:
            with self.subTest(pattern=pat):
                self.check(["-c", pat], data, b"0\n", 1)
        self.check(["-xc", "cat "], b"cat \xe9\n", b"0\n", 1)
        self.check(["-Ec", "^cat|dog$"], b"cat\xe9\n\xe9dog\n", b"2\n")

    def test_raw_names_and_patterns(self):
        name = b"caf\xe9"
        data = name + b" x\n"
        (self.root / os.fsdecode(name)).write_bytes(data)
        self.check(["-ar", "caf"], b"", name + b":" + data)
        self.check(["-a", name, name], b"", data)
        (self.root / "pf").write_bytes(name + b"\n")
        self.check(["-af", "pf"], data + b"caf\xea\n", data)

    def test_implicit_root(self):
        for d in [".git", "src"]:
            (self.root / d).mkdir()
            (self.root / d / "x").write_bytes(b"cat\n")
        args = ["-r", "--exclude-dir=.*", "cat"]
        self.check(args, b"", b"src/x:cat\n")
        self.check([*args, "."], b"", b"", 1)

    def test_context_cluster(self):
        for flag in ["-n1", "-1n", "-in3"]:
            with self.subTest(flag=flag):
                self.check([flag, "hit"], b"a\nhit\nb\n", b"1-a\n2:hit\n3-b\n")
        self.check(["-n1e2"], b"a\n2\nb\n", b"1-a\n2:2\n3-b\n")


if __name__ == "__main__":
    unittest.main()
