"""Run with a built Breenix tar. The PATH probes only forward bytes."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TAR = Path(sys.argv.pop(1)).resolve()
SUITE = Path(__file__).with_name("suite")
FORMATS = [
    ("tgz", "extract-gzip", b"\x1f\x8b"),
    ("tbz2", "extract-bzip2", b"BZh"),
    ("xz", "extract-xz", b"\xfd7zXZ\0"),
    ("tlz", "legacy-read", b"]\0\0"),
]


class Filters(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        (self.root / "data").write_bytes(bytes(range(256)) * 2048)

    def tar(self, *args, data=b"", status=0):
        p = subprocess.run([TAR, *args], input=data, capture_output=True,
                           cwd=self.root, env=dict(os.environ, PATH=str(self.root)), timeout=15)
        self.assertEqual(p.returncode, status, (args, p.stderr))
        return p.stdout if not status else p.stderr

    def test_auto(self):
        for suffix, _, magic in FORMATS:
            with self.subTest(suffix=suffix):
                name = f"bundle.{suffix}"
                self.tar("caf", name, "data")
                self.assertTrue((self.root / name).read_bytes().startswith(magic))
                (self.root / name).rename(self.root / "opaque")
                self.assertEqual(self.tar("-tf", "opaque"), b"data\n")

    def test_signature_before_suffix(self):
        for _, fixture, _ in FORMATS + [("Z", "extract-compress", b"")]:
            with self.subTest(fixture=fixture):
                (self.root / "wrong.lz").write_bytes((SUITE / f"inputs/{fixture}.in").read_bytes())
                self.assertEqual(self.tar("-tf", "wrong.lz"), b"member\n")

    def test_filter_path(self):
        for flag, name in [("-Z", "compress"), ("--zstd", "zstd"), ("--lzip", "lzip"),
                           ("--lzop", "lzop"), ("-Iprobe 'x y'", "probe")]:
            with self.subTest(name=name):
                self.assertIn(name.encode(), self.tar("-cf", "-", flag, "data", status=2))
                probe = self.root / name
                probe.write_text('#!/bin/sh\nprintf "%s\\n" "$0" "$@" > called\nexec /bin/cat\n')
                probe.chmod(0o755)
                out = self.tar("-cf", "-", flag, "data")
                args = ["x y"] if name == "probe" else []
                self.assertEqual((self.root / "called").read_text().splitlines(), [str(probe), *args])
                if flag != "-Z":
                    self.assertEqual(self.tar("-tf", "-", flag, data=out), b"data\n")
                    self.assertEqual((self.root / "called").read_text().splitlines(),
                                     [str(probe), *args, "-d"])

    def test_bad_trailer_and_conflict(self):
        self.assertIn(b"Conflicting", self.tar("-czjf", "-", "data", status=2))
        for _, fixture, _ in FORMATS[:3]:
            with self.subTest(fixture=fixture):
                (self.root / "broken").write_bytes((SUITE / f"inputs/{fixture}.in").read_bytes()[:-5])
                self.assertTrue(self.tar("-tf", "broken", status=2))


if __name__ == "__main__":
    unittest.main()
