"""Build cwork, the toolchain suite's own C workload, with the host's C compiler.

The on-box c-workload cases build the same sources with Breenix's compiler and
compare `cwork selftest` with expected-selftest.out; this test pins that file to
what a conforming compiler produces, at two optimization levels and under the
undefined-behaviour sanitizer, and checks the commands against Python's own
SHA-256 and base64.
"""

import base64
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "toolchain/corpus/c-workload"
TARGETS = ("generate", "library", "group-1", "group-2", "group-3", "group-4", "commands", "link")


def make(out, *targets, cflags="-std=gnu11 -O2 -Wall -Werror", ldflags=""):
    cc = os.environ.get("CC", "clang")
    subprocess.run(["make", "-s", "-j8", "-f", str(SOURCE / "Makefile"), f"SRC={SOURCE}", f"OUT={out}",
                    f"CC={cc}", f"CFLAGS={cflags}", f"LDFLAGS={ldflags}", *targets], check=True)


def run(program, *args, data=b""):
    return subprocess.run([str(program), *args], input=data, capture_output=True, check=True).stdout


class CWorkloadTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix="c-workload-")
        cls.out = Path(cls.temp.name) / "o2"
        for target in TARGETS:
            make(cls.out, target)
        cls.cwork = cls.out / "cwork"

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def test_selftest_matches_the_pinned_digests(self):
        self.assertEqual(run(self.cwork, "selftest").decode(), (SOURCE / "expected-selftest.out").read_text())

    def test_selftest_is_the_same_unoptimized_and_under_ubsan(self):
        expected = (SOURCE / "expected-selftest.out").read_text()
        ubsan = "-fsanitize=undefined -fno-sanitize-recover=all"
        for name, cflags, ldflags in (("o0", "-std=gnu11 -O0 -Wall -Werror", ""),
                                      ("ubsan", f"-std=gnu11 -O1 -Wall -Werror {ubsan}", ubsan)):
            out = Path(self.temp.name) / name
            for target in TARGETS:
                make(out, target, cflags=cflags, ldflags=ldflags)
            self.assertEqual(run(out / "cwork", "selftest").decode(), expected, name)

    def test_generator_output_is_repeatable(self):
        again = Path(self.temp.name) / "again"
        again.mkdir()
        subprocess.run([str(self.out / "gen/gen"), str(again), "208"], check=True)
        names = sorted(path.name for path in again.iterdir())
        self.assertEqual(len(names), 211)
        for name in names:
            self.assertEqual((again / name).read_bytes(), (self.out / "gen" / name).read_bytes(), name)

    def test_build_size(self):
        objects = list(self.out.rglob("*.o"))
        lines = sum(len(path.read_bytes().splitlines()) for path in (self.out / "gen").glob("*.c"))
        self.assertGreaterEqual(len(objects), 218)
        self.assertGreater(lines, 40000)

    def test_commands(self):
        data = bytes(range(256)) * 3 + b"tail"
        self.assertEqual(run(self.cwork, "sha256sum", data=data),
                         hashlib.sha256(data).hexdigest().encode() + b"  -\n")
        encoded = base64.encodebytes(data)
        self.assertEqual(run(self.cwork, "base64", data=data), encoded)
        self.assertEqual(run(self.cwork, "base64", "-d", data=encoded), data)
        bad = subprocess.run([str(self.cwork), "base64", "-d"], input=b"QQ=A\n", capture_output=True)
        self.assertEqual(bad.returncode, 1)
        self.assertEqual(run(self.cwork, "sort", "-n", "-r", "-u", data=b"10\n9\n100\n9\nb\n"), b"100\n10\n9\nb\n")
        self.assertEqual(run(self.cwork, "sort", data=b"b\n\xff\na\n"), b"a\nb\n\xff\n")
        self.assertEqual(run(self.cwork, "wc", data=b"one two\nthree\n"), b"2 3 14\n")
        self.assertEqual(run(self.cwork, "calc", "-(6 * 7) + 100 % 7 - 9 / 2"), b"-44\n")
        failed = subprocess.run([str(self.cwork), "calc", "1 / (2 - 2)"], capture_output=True)
        self.assertEqual((failed.returncode, failed.stderr), (1, b"cwork: division by zero: 1 / (2 - 2)\n"))
        self.assertEqual(run(self.cwork, "list"), b"base64\ncalc\nlist\nselftest\nsha256sum\nsort\nwc\n")
        link = Path(self.temp.name) / "wc"
        shutil.copyfile(self.cwork, link)
        link.chmod(0o755)
        self.assertEqual(run(link, data=b"x"), b"0 1 1\n")


if __name__ == "__main__":
    unittest.main()
