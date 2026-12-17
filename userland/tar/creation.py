"""Linux host checks for live file identities and post-write changes."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TAR = Path(sys.argv.pop(1)).resolve()


class Creation(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.d = self.root / "d"
        self.d.mkdir()
        self.member = self.d / "file"
        self.member.write_bytes(b"data")

    def tar(self, *args, status=0):
        p = subprocess.run([TAR, *args], cwd=self.root, capture_output=True, timeout=5)
        self.assertEqual(p.returncode, status, (args, p.stderr))
        return p

    def test_link_count(self):
        os.link(self.member, self.d / "other")
        p = self.tar("-clf", "a", "d/file")
        self.assertEqual(p.stderr, "tar: Missing links to ‘d/file’.\n".encode())
        self.assertEqual(self.tar("-cf", "a", "--check-links", "d").stderr, b"")

    def test_cycle(self):
        (self.d / "loop").symlink_to(".")
        self.assertIn(b"cycle", self.tar("-cf", "a", "--dereference", "d", status=2).stderr)
        self.assertEqual(self.tar("-tf", "a").stdout, b"d/\nd/file\n")

    def test_followed_tree_is_not_removed(self):
        (self.root / "alias").symlink_to("d")
        self.tar("-chf", "a", "--remove-files", "alias", status=2)
        self.assertEqual(self.member.read_bytes(), b"data")

    def test_ignore_scope(self):
        (self.d / ".skip").write_bytes(b"file\n")
        self.tar("-cf", "a", "--exclude-ignore-recursive=.skip", "d", "d/file")
        self.assertEqual(self.tar("-tf", "a").stdout, b"d/\nd/.skip\nd/file\n")

    def test_snapshot(self):
        snap = self.root / "snap"
        m = self.d.stat()
        for flags, expected in [
            (["--no-check-device"], b"d/\n"),
            (["--no-check-device", "--check-device"], b"d/\nd/file\n"),
            (["--level=0"], b"d/\nd/file\n"),
        ]:
            # GNU snapshot format 0. A future cutoff makes this independent
            # of the filesystem's timestamp resolution.
            dev = m.st_dev if flags == ["--level=0"] else m.st_dev ^ 1
            snap.write_bytes(f"4102444800\n{dev} {m.st_ino} d\n".encode())
            self.tar("-cf", "a", "-g", "snap", *flags, "d")
            self.assertEqual(self.tar("-tf", "a").stdout, expected)
            self.assertIn(b"\0" + str(m.st_dev).encode() + b"\0", snap.read_bytes())

    def test_verify_reads_payload(self):
        p = self.tar("-cf", "a", "--verify", "--checkpoint=1",
                     "--checkpoint-action=exec=printf edit > d/file", "d/file", status=1)
        self.assertIn(b"d/file: Contents differ", p.stdout)

    def test_map_bytes(self):
        (self.root / "map").write_bytes(b"+%d 'a\xff b:47' # translated\n" % os.getuid())
        header = self.tar("-cf", "-", "--owner-map=map", "d/file").stdout
        self.assertEqual(header[265:270], b"a\xff b\0")
        self.assertEqual(int(header[108:115], 8), 47)


if __name__ == "__main__":
    unittest.main()
