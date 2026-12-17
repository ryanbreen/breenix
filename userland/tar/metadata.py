"""Creation checks for live descriptors, sparse maps, and varying header fields."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TAR = Path(sys.argv.pop(1)).resolve()
FIXED = ["--numeric-owner", "--owner=0", "--group=0", "--mtime=@946684800"]


class Metadata(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.member = self.root / "member"
        self.member.write_bytes(b"DATA")
        self.member.chmod(0o644)

    def run_tar(self, *args, stdin=b"", status=0):
        result = subprocess.run([TAR, *args], cwd=self.root, input=stdin,
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, status, result.stderr)
        if status == 2:
            self.assertIn(b"Child returned status 1", result.stderr)
        return result.stdout

    def test_large_file_list(self):
        # Repeat one empty file to exercise list expansion without a large tree.
        (self.root / "big").mkdir()
        (self.root / "big/f000001").touch()
        count = 210_000
        self.run_tar("-cf", "out", "-b1", "--numeric-owner", "--null", "-T", "-",
                     stdin=b"big/f000001\0" * count)
        self.assertEqual((self.root / "out").stat().st_size, (count + 2) * 512)

    def test_backup_flags(self):
        directory = self.root / "dir"
        directory.mkdir()
        for name in ("a~", "#a#", ".#a", "keep"):
            (directory / name).touch()
        out = self.run_tar("-cf", "-", "--anchored", "--no-wildcards-match-slash",
                           "--exclude-backups", "dir")
        self.assertEqual(self.run_tar("-tf", "-", stdin=out), b"dir/\ndir/keep\n")

    def test_ordinary_list_options(self):
        (self.root / "-dash").touch()
        (self.root / "literal").write_bytes(b"-dash\n")
        (self.root / "normal").write_bytes(b"\n-dash\n-v\n-Csub\nin\n")
        (self.root / "sub").mkdir()
        (self.root / "sub/in").touch()
        result = subprocess.run([TAR, "-cf", "out", "--verbatim-files-from", "-T", "literal",
                                 "--no-verbatim-files-from", "-T", "normal"],
                                cwd=self.root, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stderr, b"tar: normal:2: unrecognized option\n"
                         b"tar: normal:3: unrecognized option\n"
                         b"tar: Exiting with failure status due to previous errors\n")
        self.assertEqual(self.run_tar("-tf", "out"), b"-dash\nin\n")

    def test_hard_dereference(self):
        os.link(self.member, self.root / "copy")
        archive = self.run_tar("-cf", "-", "--hard-dereference", "member", "copy")
        self.assertEqual(self.run_tar("-xOf", "-", "copy", stdin=archive), b"DATA")

    def test_sparse(self):
        with self.member.open("ab") as f:
            f.truncate(65536)
        for version in ("gnu", "00", "01", "10"):
            with self.subTest(version=version):
                opts = [] if version == "gnu" else [
                    "--format=pax", "--pax-option=delete=atime,delete=ctime",
                    "--sparse-version=" + ".".join(version)]
                out = self.run_tar("-cf", "-", "-b1", *FIXED, *opts,
                                   "--hole-detection=raw", "member")
                reference = (Path(__file__).resolve().parent / "suite" / "inputs" /
                             f"restore-gap-{version}.in").read_bytes()
                if version in ("01", "10"):
                    # GNU sparse names contain the writer's process ID.
                    for archive in (reference, out):
                        self.assertRegex(archive[1024:1124], rb"^\./GNUSparseFile\.\d+/member\0")
                        self.assertEqual(int(archive[1172:1178], 8),
                                         sum(archive[1024:1172] + b" " * 8 + archive[1180:1536]))
                    self.assertEqual(out[1124:1172] + out[1180:], reference[1124:1172] + reference[1180:])
                    self.assertEqual(out[:1024], reference[:1024])
                else:
                    self.assertEqual(out, reference)
                self.assertEqual(self.run_tar("-xOf", "-", stdin=out), self.member.read_bytes())

    def test_seek(self):
        with self.member.open("ab") as f:
            f.truncate(8 * 1024 * 1024)
        out = self.run_tar("-cf", "-", "--hole-detection=seek", "member")
        self.assertEqual(out[156:157], b"S")
        self.assertLess(len(out), self.member.stat().st_size)
        self.assertEqual(self.run_tar("-xOf", "-", stdin=out), self.member.read_bytes())

    def test_replace_time(self):
        os.utime(self.member, ns=(123000000001, 456000000002))
        self.run_tar("-cf", "-", "--atime-preserve=replace", "member")
        self.assertEqual(self.member.stat().st_atime_ns, 123000000001)
        self.assertEqual(self.member.stat().st_mtime_ns, 456000000002)

    def test_restore_denied_keeps_children(self):
        # Run unprivileged against readable, system-owned time zone data.
        zones = Path("/usr/share/zoneinfo")
        result = subprocess.run([TAR, "-cf", "-", "--atime-preserve=replace",
                                 "-C", zones, "Etc"], cwd=self.root,
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 2, result.stderr)
        names = self.run_tar("-tf", "-", stdin=result.stdout).splitlines()
        self.assertIn(b"Etc/UTC", names)
        self.assertIn(b"tar: Etc: Cannot utime:", result.stderr)
        self.assertIn(b"tar: Etc/UTC: Cannot utime:", result.stderr)

    def test_failed_filter_keeps_source(self):
        self.run_tar("-cf", "out", "-I", "false", "--remove-files", "member", status=2)
        self.assertEqual(self.member.read_bytes(), b"DATA")

    def test_nonempty_directory_reports_failure(self):
        source = self.root / "d"
        source.mkdir()
        self.member.rename(source / "f")
        (source / "k.keep").write_bytes(b"keep")
        result = subprocess.run([TAR, "-cf", "out", "--remove-files",
                                 "--exclude=*.keep", "d"], cwd=self.root,
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(result.stderr, b"tar: d: Cannot rmdir: Directory not empty\n"
                         b"tar: Exiting with failure status due to previous errors\n")
        self.assertEqual((source / "k.keep").read_bytes(), b"keep")
        self.assertFalse((source / "f").exists())

    def test_remove_around_missing_operand(self):
        (self.root / "b").write_bytes(b"B")
        (self.root / "d").mkdir()
        (self.root / "d/f").write_bytes(b"F")
        result = subprocess.run([TAR, "-cf", "out", "--remove-files",
                                 "member", "missing", "b", "d"], cwd=self.root,
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(self.run_tar("-xOf", "out"), b"DATABF")
        self.assertEqual(list(self.root.iterdir()), [self.root / "out"])

    def test_remove_after_filter(self):
        self.run_tar("-czf", "out.gz", "--remove-files", "member")
        self.assertFalse(self.member.exists())
        self.assertEqual(self.run_tar("-xOf", "out.gz"), b"DATA")

    def test_byte_names(self):
        out = self.run_tar("-cf", "-", b"--owner=\xfe:17", b"--group=\xff:19",
                           b"--label=\xfd", "member")
        self.assertEqual(self.run_tar("--test-label", "-f", "-", stdin=out), b"\xfd\n")
        self.assertEqual(out[777:779], b"\xfe\0")
        self.assertEqual(out[809:811], b"\xff\0")

    def test_inode_sort(self):
        files = [self.member, self.root / "b", self.root / "a"]
        for file in files:
            file.touch()
        out = self.run_tar("-cf", "-", "--sort=inode", ".")
        names = self.run_tar("-tf", "-", stdin=out).splitlines()
        self.assertEqual(names, [b"./"] + [b"./" + p.name.encode() for p in
                                          sorted(files, key=lambda p: p.stat().st_ino)])


if __name__ == "__main__":
    unittest.main()
