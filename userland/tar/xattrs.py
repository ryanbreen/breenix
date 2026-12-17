"""Check attribute bytes and inode selection beyond the output-tree format."""
import ctypes
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TAR = Path(sys.argv.pop(1)).resolve()
INPUT = Path(__file__).with_name("suite") / "inputs"
VALUE = b"a\0b\n=\xff"


def attr(path, name, value=None):
    if sys.platform != "darwin":
        if value is None:
            return os.getxattr(path, name)
        return os.setxattr(path, name, value)
    # Darwin getxattr(2) and setxattr(2) take a position and options.
    api = ctypes.CDLL(None, use_errno=True)
    if value is None:
        buf = ctypes.create_string_buffer(65536)
        n = api.getxattr(bytes(path), name, buf, len(buf), 0, 0)
        if n >= 0:
            return buf.raw[:n]
    elif api.setxattr(bytes(path), name, value, len(value), 0, 0) == 0:
        return
    error = ctypes.get_errno()
    raise OSError(error, os.strerror(error))


class Attributes(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.dest = self.root / "dest"
        self.dest.mkdir()
        self.file = self.dest / "member"
        self.archive = (INPUT / "x-list.in").read_bytes()

    def tar(self, *args, data=None):
        p = subprocess.run([TAR, *args], cwd=self.dest, input=data,
                           capture_output=True, timeout=5)
        self.assertEqual((p.returncode, p.stderr), (0, b""))
        return p.stdout

    def test_extract(self):
        outside = self.root / "outside"
        outside.write_bytes(b"keep")
        attr(outside, b"user.first", b"old")
        self.file.symlink_to(outside)
        self.tar("-xf", "-", "--xattrs", "--xattrs-exclude=user.s*", data=self.archive)
        self.assertEqual(attr(self.file, b"user.first"), VALUE)
        self.assertEqual(attr(self.file, b"user.empty"), b"")
        for name in (b"user.second", b"trusted.other"):
            with self.assertRaises(OSError):
                attr(self.file, name)
        self.assertEqual(attr(outside, b"user.first"), b"old")

    def test_overwrite(self):
        self.file.write_bytes(b"old")
        attr(self.file, b"user.old", b"9")
        with self.file.open("rb") as opened:
            self.tar("-xf", "-", "--overwrite", "--xattrs", data=self.archive)
            self.assertEqual(opened.read(), b"hi\0\xff\n")
        self.assertEqual(attr(self.file, b"user.first"), VALUE)
        with self.assertRaises(OSError):
            attr(self.file, b"user.old")
        self.tar("-xf", "-", "--overwrite", "--xattrs",
                 data=(INPUT / "unpack-gnu.in").read_bytes())
        self.assertEqual(attr(self.file, b"user.first"), VALUE)
        self.tar("-xf", "-", "--overwrite", "--xattrs-include=user.none",
                 data=self.archive)
        with self.assertRaises(OSError):
            attr(self.file, b"user.first")

    def test_create(self):
        self.file.write_bytes(b"hello")
        attr(self.file, b"user.a=b%", VALUE)
        attr(self.file, b"user.skip", b"skip")
        attr(self.dest, b"user.dir", b"dir")
        archive = self.tar("-cf", "-", "--xattrs", "--xattrs-exclude=*.skip",
                           "--xattrs-include=user.a*", "--xattrs-include=user.[ds]*", ".")
        self.assertIn(b" SCHILY.xattr.user.a%3Db%25=" + VALUE + b"\n", archive)
        self.assertIn(b" SCHILY.xattr.user.dir=dir\n", archive)
        self.assertNotIn(b"user.skip", archive)
        self.file.unlink()
        attr(self.dest, b"user.dir", b"old")
        self.tar("-xf", "-", "--xattrs", data=archive)
        self.assertEqual(attr(self.file, b"user.a=b%"), VALUE)
        self.assertEqual(attr(self.dest, b"user.dir"), b"dir")

    def test_directory(self):
        self.file.mkdir()
        attr(self.file, b"user.dir", b"new")
        archive = self.tar("-cf", "-", "--xattrs", "member")
        attr(self.file, b"user.dir", b"keep")
        self.tar("-xf", "-", "--xattrs", "--no-overwrite-dir", data=archive)
        self.assertEqual(attr(self.file, b"user.dir"), b"keep")
        self.tar("-xf", "-", "--xattrs", data=archive)
        self.assertEqual(attr(self.file, b"user.dir"), b"new")

    def test_bytes(self):
        archive = self.archive.replace(b"user.first", b"user.\xffirst")
        listing = self.tar("-tvvf", "-", b"--xattrs-include=user.\xff*",
                           b"--xattrs-exclude=user.??irst", data=archive)
        self.assertIn(b"  x: 6 user.\xffirst\n", listing)
        self.assertNotIn(b"user.second", listing)


if __name__ == "__main__":
    unittest.main()
