"""Checks for extraction results that depend on time, process IDs, or inodes."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

TAR = Path(sys.argv.pop(1)).resolve()
INPUT = Path(__file__).with_name("suite") / "inputs"


class Extraction(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.dest = self.root / "dest"
        self.dest.mkdir()
        self.file = self.dest / "member"

    def unpack(self, *args, archive="unpack-gnu", status=0):
        data = (INPUT / (archive + ".in")).read_bytes()
        p = subprocess.run([TAR, "-xf", "-", *args], input=data, cwd=self.dest,
                           capture_output=True, timeout=5)
        self.assertEqual(p.returncode, status, p.stderr)
        return p

    def test_touch(self):
        start = int(time.time())
        self.unpack("--touch")
        self.assertGreaterEqual(int(self.file.stat().st_mtime), start)

    def test_same_owner(self):
        # The GNU input requests UID and GID zero. An unprivileged caller
        # must see the failure and still get the file's data and mode.
        privileged = os.geteuid() == 0
        p = self.unpack("--same-owner", status=0 if privileged else 2)
        if not privileged:
            self.assertIn(b"member: Cannot change ownership to uid 0, gid 0", p.stderr)
        self.assertEqual(self.file.stat().st_uid, os.geteuid())
        self.assertEqual(self.file.stat().st_mode & 0o777, 0o751)
        self.assertEqual(self.file.read_bytes(), b"hi\0\xff\n")

    def test_same_owner_across_directories(self):
        # The command archive leaves src/ after src/A.txt to write member.
        privileged = os.geteuid() == 0
        p = self.unpack("--same-owner", archive="command", status=0 if privileged else 2)
        self.assertEqual((self.dest / "src/A.txt").read_bytes(), b"A")
        self.assertEqual(self.file.read_bytes(), b"hi\0\xff\n")
        if not privileged:
            for name in (b"src/A.txt", b"src", b"member"):
                self.assertIn(name + b": Cannot change ownership to uid 0, gid 0", p.stderr)

    def test_keep_file_under_directory_member(self):
        existing = self.dest / "src"
        existing.write_bytes(b"keep")
        p = self.unpack("-k", "--no-recursion", "src/", archive="keep-dir")
        self.assertEqual(p.stderr, b"")
        self.assertEqual(existing.read_bytes(), b"keep")

    def test_overwrite(self):
        self.file.write_bytes(b"old")
        with self.file.open("rb") as opened:
            self.unpack("--overwrite")
            self.assertEqual(opened.read(), b"hi\0\xff\n")

    def check_overwrite_refused(self):
        p = self.unpack("--overwrite", status=2)
        self.assertEqual(p.stderr, b"tar: member: Cannot open: Is a directory\n"
                                   b"tar: Exiting with failure status due to previous errors\n")
        self.assertTrue(self.file.is_dir())

    def test_overwrite_empty_directory(self):
        self.file.mkdir()
        self.check_overwrite_refused()

    def test_overwrite_nonempty_directory(self):
        self.file.mkdir()
        child = self.file / "child"
        child.write_bytes(b"safe")
        self.check_overwrite_refused()
        self.assertEqual(child.read_bytes(), b"safe")

    def test_outside_link(self):
        outside = self.root / "outside"
        outside.write_bytes(b"safe")
        os.link(outside, self.file)
        self.unpack("--overwrite")
        self.assertEqual(outside.read_bytes(), b"safe")
        self.assertEqual(self.file.read_bytes(), b"hi\0\xff\n")

    def test_recursive_link(self):
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "data").write_bytes(b"safe")
        self.file.mkdir()
        (self.file / "link").symlink_to(outside)
        self.unpack("--recursive-unlink")
        self.assertEqual((outside / "data").read_bytes(), b"safe")
        self.assertEqual(self.file.read_bytes(), b"hi\0\xff\n")

    def test_directory_timing(self):
        start = int(time.time())
        self.unpack(archive="defer")
        self.assertGreaterEqual(int((self.dest / "src").stat().st_mtime), start)

    def test_command_failure(self):
        p = self.unpack("--to-command=exit 7", status=2)
        self.assertRegex(p.stderr, rb"^tar: [0-9]+: Child returned status 7\ntar: Exiting with failure status due to previous errors\n$")

    def test_command_reset(self):
        p = self.unpack("--to-command=exit 7", "--ignore-command-error",
                        "--no-ignore-command-error", status=2)
        self.assertRegex(p.stderr, rb"^tar: [0-9]+: Child returned status 7\n")

    def test_top_is_file(self):
        self.unpack("--one-top-level=member")
        self.assertEqual(self.file.read_bytes(), b"hi\0\xff\n")

    def test_top_file_blocks_child_link(self):
        self.file.write_bytes(b"data")
        alias = self.dest / "alias"
        os.link(self.file, alias)
        subprocess.run([TAR, "-cf", "links.tar", "member", "alias"],
                       cwd=self.dest, check=True, timeout=5)
        self.file.unlink()
        alias.unlink()
        p = subprocess.run([TAR, "-xf", "links.tar", "--one-top-level=member"],
                           cwd=self.dest, capture_output=True, timeout=5)
        self.assertEqual(p.returncode, 2, p.stderr)
        self.assertEqual(self.file.read_bytes(), b"data")
        self.assertFalse(alias.exists())

    def test_top_destination_paths(self):
        for top in ("../out", self.root / "absolute"):
            with self.subTest(top=top):
                self.unpack(f"--one-top-level={top}")
                self.assertEqual((self.dest / top / "member").read_bytes(), b"hi\0\xff\n")

    def test_deduced_top_link(self):
        real = self.root / "real"
        real.mkdir()
        (self.dest / "a").symlink_to(real)
        (self.dest / "a.tar").write_bytes((INPUT / "unpack-gnu.in").read_bytes())
        subprocess.run([TAR, "-xf", "a.tar", "--one-top-level"], cwd=self.dest,
                       check=True, timeout=5)
        self.assertEqual((real / "member").read_bytes(), b"hi\0\xff\n")

    def test_container_boundary(self):
        archive = self.dest / "tree.tar"
        archive.write_bytes((INPUT / "command.in").read_bytes())
        outside = self.root / "outside"
        outside.mkdir()
        (self.dest / "src").symlink_to(outside)
        subprocess.run([TAR, "-xf", archive, "--one-top-level"], cwd=self.dest,
                       check=True, timeout=5)
        self.assertEqual((self.dest / "tree/src/A.txt").read_bytes(), b"A")
        (self.dest / "tree/src/A.txt").unlink()
        (self.dest / "tree/src").rmdir()
        (self.dest / "tree/src").symlink_to("../../outside")
        self.unpack("--one-top-level=tree", "--keep-directory-symlink",
                    archive="command", status=2)
        self.assertEqual(list(outside.iterdir()), [])

    def test_backup_before_keep(self):
        for flag in ("--keep-old-files", "--skip-old-files", "--keep-newer-files"):
            with self.subTest(flag=flag):
                self.file.write_bytes(b"old")
                os.utime(self.file, (2000000000, 2000000000))
                p = self.unpack("--backup=simple", flag)
                self.assertEqual(p.stderr, b"")
                self.assertEqual(self.file.read_bytes(), b"hi\0\xff\n")
                backup = self.dest / "member~"
                self.assertEqual(backup.read_bytes(), b"old")
                backup.unlink()

    def test_backup_bytes(self):
        self.file.write_bytes(b"old")
        self.unpack(b"--suffix=.\xff", "--overwrite")
        self.assertEqual((self.dest / os.fsdecode(b"member.\xff")).read_bytes(), b"old")
        self.assertEqual(self.file.read_bytes(), b"hi\0\xff\n")

    def test_restore_reset(self):
        start = int(time.time())
        self.unpack("--delay-directory-restore", "--no-delay-directory-restore",
                    archive="defer")
        self.assertGreaterEqual(int((self.dest / "src").stat().st_mtime), start)

    def test_conflict(self):
        p = self.unpack("--skip-old-files", "-U", status=2)
        self.assertIn(b"'--unlink-first' cannot be used with '--skip-old-files'", p.stderr)
        self.assertFalse(self.file.exists())


if __name__ == "__main__":
    unittest.main()
