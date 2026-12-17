"""Run with a built Breenix tar. Exercise edits that need multiple invocations."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TAR = Path(sys.argv.pop(1)).resolve()
SUITE = Path(__file__).with_name("suite")


class Operations(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.archive = self.root / "a"
        self.member = self.root / "member"
        self.member.write_bytes(b"old")
        os.utime(self.member, (100, 100))

    def tar(self, *args, status=0, data=b"", error=None):
        p = subprocess.run([TAR, *args], input=data, capture_output=True,
                           cwd=self.root, timeout=5)
        self.assertEqual(p.returncode, status, (args, p.stderr))
        if error:
            self.assertIn(error, p.stderr)
        return p.stdout

    def test_append_after_cancel(self):
        # The suffix would normally select gzip. Only the plain output
        # from --no-auto-compress can be edited, even with that suffix.
        self.tar("-caf", "a.gz", "--no-auto-compress", "member")
        self.tar("--append", "-f", "a.gz", "member")
        self.assertEqual(self.tar("-tf", "a.gz"), b"member\nmember\n")

    def test_ignore_zeros_with_short_file_tail(self):
        other = self.root / "other"
        other.write_bytes(b"second")
        self.archive.write_bytes(self.tar("-cf", "-", "member") +
                                 self.tar("-cf", "-", "other") + b"garbage")
        self.member.unlink()
        other.unlink()
        for flag, expected in [("-tif", b"member\nother\n"), ("-xif", b"")]:
            with self.subTest(flag=flag):
                p = subprocess.run([TAR, flag, "a"], cwd=self.root, capture_output=True, timeout=5)
                self.assertEqual((p.returncode, p.stdout, p.stderr), (0, expected, b""))
        self.assertEqual(self.member.read_bytes(), b"old")
        self.assertEqual(other.read_bytes(), b"second")

    def test_update_tree(self):
        d = self.root / "dir"
        d.mkdir()
        self.member.rename(d / "member")
        os.utime(d, (200, 200))
        self.tar("cf", "a", "dir")
        (d / "member").write_bytes(b"new")
        os.utime(d / "member", (150, 150))
        self.tar("uf", "a", "dir")
        self.tar("--update", "-f", "a", "dir")
        self.assertEqual(self.tar("-tf", "a"), b"dir/\ndir/member\ndir/member\n")

    def test_delete_starting_file(self):
        original = (SUITE / "inputs/command.in").read_bytes()
        self.archive.write_bytes(original)
        self.tar("--delete", "-f", "a", "-K", "member", status=2,
                 error=b"'--starting-file' cannot be used with '-D'\nTry ")
        self.assertEqual(self.archive.read_bytes(), original)

    def test_delete_in_read_only_directory(self):
        d = self.root / "shared"
        d.mkdir()
        (self.root / "keep").write_bytes(b"kept")
        self.tar("-cf", "shared/a", "member", "keep")
        os.link(d / "a", self.archive)
        d.chmod(0o555)
        self.addCleanup(d.chmod, 0o755)
        self.tar("--delete", "-f", "shared/a", "member")
        self.assertEqual(self.tar("-tf", "a"), b"keep\n")

    def test_delete_extensions(self):
        # Keep a sparse member's map, drop the long name with its member,
        # and preserve a following byte name across both edits.
        name = "n" * 120
        (self.root / name).write_bytes(b"payload")
        raw = b"f\xff\xfeile"
        (self.root / "tail").write_bytes((SUITE / "inputs/native.in").read_bytes())
        for fmt in ("gnu", "pax"):
            self.member.write_bytes((bytes(1024) + b"x" * 512) * 26)
            self.tar("-cSf", "a", "--format=" + fmt, name, "member", name)
            self.tar("--catenate", "-f", "a", "tail")
            self.tar("--delete", "-f", "a", name)
            self.assertEqual(self.tar("-tf", "a"), b"member\n" + raw + b"\n")
            self.tar("-df", "a", "member")
            self.tar("--delete", "-f", "a", raw)
            self.assertEqual(self.tar("-tf", "a"), b"member\n")

    def test_compare_directory_mode(self):
        d = self.root / "dd"
        d.mkdir()
        d.chmod(0o755)
        self.tar("-cf", "a", "dd")
        d.chmod(0o700)
        self.assertEqual(self.tar("-dvf", "a", status=1),
                         b"dd/\ndd: Mode differs\n")

    def test_compare_bytes_links_and_holes(self):
        self.member.write_bytes(bytes(8192) + b"!" + bytes(8192))
        os.link(self.member, self.root / "h")
        (self.root / "s").symlink_to("member")
        self.tar("-cSf", "a", "member", "h", "s")
        self.tar("--compare", "-f", "a")
        t = self.member.stat().st_mtime_ns
        with self.member.open("r+b") as f:
            f.write(b"x")
        os.utime(self.member, ns=(t, t))
        (self.root / "h").unlink()
        (self.root / "h").write_bytes(self.member.read_bytes())
        (self.root / "s").unlink()
        (self.root / "s").symlink_to("h")
        diff = self.tar("-df", "a", status=1)
        for name in (b"member", b"h", b"s"):
            self.assertIn(name + b":", diff)

    def test_global_survives_delete(self):
        self.archive.write_bytes((SUITE / "inputs/global.in").read_bytes())
        self.tar("--delete", "-f", "a", "a")
        self.assertIn(b"42/0", self.tar("-tvf", "a", "--numeric-owner"))

    def test_concatenate_rejects_non_archive(self):
        # Two member blocks and two end blocks, without record padding.
        data = self.tar("-cf", "-", "member")[:2048]
        for source in (b"hello world\n", b"x" * 512):
            with self.subTest(size=len(source)):
                self.archive.write_bytes(data)
                (self.root / "notes").write_bytes(source)
                self.tar("-Af", "a", "notes", status=2,
                         error=b"notes: This does not look like a tar archive")
                self.assertEqual(self.archive.read_bytes(), data)

    def test_reject_damaged_archive(self):
        data = self.tar("-cf", "-", "member")
        damaged = data[:1024] + b"x" * 512 + data[1024:]
        self.archive.write_bytes(damaged)
        self.tar("--delete", "-f", "a", "member", status=2, error=b"Skipping to next header")
        self.assertEqual(self.archive.read_bytes(), damaged)
        self.archive.write_bytes(data)
        self.tar("--catenate", "-f", "a", "a", status=2, error=b"itself")
        self.assertEqual(self.archive.read_bytes(), data)


if __name__ == "__main__":
    unittest.main()
