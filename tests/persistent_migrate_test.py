#!/usr/bin/env python3
"""Exercise the migrator's copy and read-back comparison on temporary trees."""
import errno
import hashlib
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
RECEIPT = b"[migrate] manifests equal\n"
MTIME = 1_234_567_890_123_456_789
# APFS can allocate across small gaps on sync. Use an interior gap large
# enough to remain visible after the production copy is synced and reopened.
SPARSE_END = 32 * 1024 * 1024


class PersistentMigration(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        scratch = tempfile.TemporaryDirectory(prefix="persistent-migrate-test-")
        cls.addClassCleanup(scratch.cleanup)
        cls.driver = Path(scratch.name) / "copy"
        subprocess.run(
            [ROOT / "scripts/build-background.sh", "rustc", "--edition=2021",
             "-Dwarnings", ROOT / "tests/persistent_migrate_fixture.rs", "-o", cls.driver],
            check=True,
        )

    def fixture(self, root, users_layout=True):
        system = root / "ext2-system"
        generation = system / ".breenix-generations/fixture"
        shared = system / ".breenix-shared"
        for path in (root / "default", root / "home", root / "ext2-home", system / "root"):
            path.mkdir(parents=True)
        for directory in ("bin", "sbin", "usr/share/factory/etc", "root", "home", "dev", "proc",
                          "sys", "etc", "var", "opt", "srv", "tmp", "run"):
            (generation / directory).mkdir(parents=True)
        (generation / ".complete").write_text(
            "BREENIX-USERLAND 2\nfixture\nshared etc var opt srv tmp run\n"
        )
        (generation / "bin/tool").write_bytes(b"right")
        (generation / "bin/tool").chmod(0o4755)
        os.utime(generation / "bin/tool", ns=(MTIME, MTIME))
        (generation / "usr/share/factory/etc/policy").write_text("factory")
        os.symlink("../bin/tool", generation / "sbin/link")
        os.utime(generation / "sbin/link", ns=(MTIME, MTIME), follow_symlinks=False)
        (root / "ext2-home/profile").write_text("home")
        if users_layout:
            for directory in ("etc", "var", "opt", "srv", "tmp", "run"):
                (shared / directory).mkdir(parents=True)
            (shared / ".layout-v2").write_text("BREENIX-SHARED 2\n")
            policy = shared / "etc/policy\tactive"
            policy.write_text("machine")
            os.link(policy, system / "root/policy")
            os.mkfifo(shared / "run/pipe", 0o640)
            (shared / "tmp").chmod(0o1777)
            os.utime(shared / "tmp", ns=(MTIME, MTIME))
            with (root / "ext2-home/sparse").open("wb") as sparse:
                sparse.write(b"a")
                sparse.seek(SPARSE_END)
                sparse.write(b"b")
        return generation

    def test_copy_preserves_layout_metadata_hard_links_and_holes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            generation = self.fixture(root)
            result = subprocess.run([self.driver, root], capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            normalized = int(stat.S_IMODE((generation / "sbin/link").lstat().st_mode) != 0o777)
            self.assertEqual(
                result.stdout, f"[migrate] normalized symlink modes: {normalized}\n".encode() + RECEIPT
            )
            source = (root / "evidence/source.tsv").read_bytes()
            self.assertEqual(source, (root / "evidence/destination.tsv").read_bytes())
            rows = [line.split(b"\t") for line in source.splitlines()]
            decoded = {bytes.fromhex(row[0].decode()): row[1:] for row in rows}
            self.assertEqual(list(decoded), sorted(decoded))
            tool = decoded[b"/gen-fixture/bin/tool"]
            self.assertEqual(tool[:2], [b"reg", b"4755"])
            self.assertEqual(tool[-3:], [
                b"5", b"1234567890.123456789", hashlib.sha256(b"right").hexdigest().encode()
            ])
            self.assertEqual(decoded[b"/gen-fixture/sbin/link"][-2], b"1234567890.123456789")
            self.assertEqual(decoded[b"/.breenix-shared/etc/policy\tactive"][4],
                             decoded[b"/root/policy"][4])
            self.assertNotEqual(decoded[b"/root/policy"][4], b"-")
            shared = root / "default/.breenix-shared"
            self.assertEqual((shared / "etc/policy\tactive").read_text(), "machine")
            self.assertEqual((root / "generation/usr/share/factory/etc/policy").read_text(), "factory")
            self.assertTrue(stat.S_ISFIFO((shared / "run/pipe").lstat().st_mode))
            self.assertEqual((shared / "tmp").stat().st_mtime_ns, MTIME)
            with (root / "home/sparse").open("rb") as copied:
                size = SPARSE_END + 1
                self.assertEqual(os.fstat(copied.fileno()).st_size, size)
                self.assertEqual(copied.read(1), b"a")
                copied.seek(size - 1)
                self.assertEqual(copied.read(), b"b")
                with self.subTest("sparse extent"):
                    if not hasattr(os, "SEEK_HOLE") or not hasattr(os, "SEEK_DATA"):
                        self.skipTest("host lacks SEEK_HOLE/SEEK_DATA")
                    try:
                        hole = os.lseek(copied.fileno(), 0, os.SEEK_HOLE)
                        if hole == size:
                            self.fail("the copied file's interior hole was not retained")
                        data = os.lseek(copied.fileno(), hole, os.SEEK_DATA)
                    except OSError as error:
                        if error.errno not in (errno.EINVAL, errno.ENOTSUP):
                            raise
                        self.skipTest(f"host filesystem does not support SEEK_HOLE/SEEK_DATA: {error}")
                    self.assertLessEqual(hole, size // 2)
                    self.assertGreater(data, size // 2)
                    self.assertLess(data, size)

    def test_planted_mismatch_exits_nonzero_without_receipt(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.fixture(root)
            result = subprocess.run([self.driver, root, "mismatch"], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn(RECEIPT, result.stdout + result.stderr)
            self.assertNotEqual((root / "evidence/source.tsv").read_bytes(),
                                (root / "evidence/destination.tsv").read_bytes())

    def test_run_latching_read_only_still_requests_poweroff(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.fixture(root)
            result = subprocess.run(
                [self.driver, root, "--vm-poweroff-run-read-only"], capture_output=True
            )
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertTrue((root / "generation").is_dir(), "destination write did not start")
            self.assertIn(b"[migrate] exit code: 1", result.stdout.splitlines())
            self.assertNotIn(RECEIPT, result.stdout)
            request = root / "poweroff-requested"
            self.assertTrue(request.is_file(), result.stderr.decode())
            self.assertEqual(request.read_bytes(), b"a" * 64)

    @unittest.skipUnless(os.chmod in os.supports_follow_symlinks,
                         "requires setting permissions on the source symlink")
    def test_symlink_modes_are_normalized_and_counted(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            generation = self.fixture(root)
            link = generation / "sbin/link"
            os.chmod(link, 0o700, follow_symlinks=False)
            self.assertEqual(stat.S_IMODE(link.lstat().st_mode), 0o700)
            result = subprocess.run([self.driver, root], capture_output=True, umask=0)
            self.assertEqual(stat.S_IMODE((root / "generation/sbin/link").lstat().st_mode),
                             0o777)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, b"[migrate] normalized symlink modes: 1\n" + RECEIPT)
            source = (root / "evidence/source.tsv").read_bytes()
            self.assertEqual(source, (root / "evidence/destination.tsv").read_bytes())
            row = next(line.split(b"\t") for line in source.splitlines()
                       if line.startswith(b"/gen-fixture/sbin/link".hex().encode() + b"\t"))
            self.assertEqual(row[1:3], [b"symlink", b"0777"])

    def test_file_and_directory_mode_differences_refuse_migration(self):
        for mismatch in ("file-mode", "directory-mode"):
            with self.subTest(mismatch=mismatch), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.fixture(root)
                result = subprocess.run([self.driver, root, mismatch], capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn(RECEIPT, result.stdout + result.stderr)
                self.assertIn(b"migration manifests differ at row ", result.stderr)
                source = (root / "evidence/source.tsv").read_bytes()
                destination = (root / "evidence/destination.tsv").read_bytes()
                self.assertEqual(
                    sum(a != b for a, b in zip(source.splitlines(), destination.splitlines(),
                                               strict=True)),
                    1,
                )

    def test_legacy_source_is_refused_before_snapshot_or_copy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.fixture(root, users_layout=False)
            result = subprocess.run([self.driver, root], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn(RECEIPT, result.stdout + result.stderr)
            self.assertIn(b"users layout", result.stderr)
            self.assertFalse((root / "generation").exists())
            self.assertEqual(list((root / "default").iterdir()), [])
            self.assertEqual(list((root / "home").iterdir()), [])


if __name__ == "__main__":
    unittest.main()
