"""Run with a built Breenix tar. No system archiver is invoked."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TAR = Path(sys.argv.pop(1)).resolve()


def directory_record(data):
    # GNU tar manual, Tar Internals. Replace the first dumpdir in the
    # GNU fixture, keeping the original directory name and permissions.
    src = Path(__file__).with_name("suite") / "inputs/inc-list.in"
    header = bytearray(src.read_bytes()[:512])
    header[124:136] = b"%011o\0" % len(data)
    header[148:156] = b" " * 8
    header[148:156] = b"%06o\0 " % sum(header)
    return header + data + bytes(-len(data) % 512) + bytes(1024)


class Incremental(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.d = self.root / "d"
        self.d.mkdir()
        self.snap = self.root / "state"

    def tar(self, *args, data=b"", status=0, error=None):
        p = subprocess.run([TAR, *args], cwd=self.root, input=data,
                           capture_output=True, timeout=5)
        self.assertEqual(p.returncode, status, (args, p.stderr))
        if error:
            self.assertIn(error, p.stderr)
        return p.stdout

    def test_levels(self):
        raw = b"d/\xff"
        with open(os.path.join(bytes(self.root), raw), "wb") as f:
            f.write(b"raw")
        (self.d / "old").write_bytes(b"remove")
        (self.d / "keep").write_bytes(b"previous")
        self.tar("cgf", "state", "base", "d")
        self.assertIn(b"Y\xff\0", self.snap.read_bytes())
        (self.d / "old").unlink()
        (self.d / "keep").write_bytes(b"changed")
        os.utime(self.d / "keep", (1, 1))  # Only ctime is recent.
        self.tar("--listed-incremental=state", "-cf", "delta", "d")
        self.assertEqual(self.tar("-tf", "delta"), b"d/\nd/keep\n")
        self.assertIn(b"N\xff\0", self.snap.read_bytes())
        dest = self.root / "restore"
        dest.mkdir()
        self.tar("-xGf", "base", "-C", "restore")
        (dest / "d" / "gone").symlink_to(self.root, target_is_directory=True)
        self.tar("-xg", "unused", "-f", "delta", "-C", "restore")
        self.assertFalse((self.root / "unused").exists())
        self.assertFalse((dest / "d/gone").is_symlink())
        self.assertFalse((dest / "d/old").exists())
        self.assertEqual((dest / "d/keep").read_bytes(), b"changed")
        with open(os.path.join(bytes(dest), raw), "rb") as f:
            self.assertEqual(f.read(), b"raw")

    def test_snapshot_versions(self):
        st = self.d.stat()
        identity = b"%d %d d" % (st.st_dev, st.st_ino)
        (self.d / "file").touch()
        future = b"4102444800"
        for old in (future + b"\n+" + identity + b"\n",
                    b"GNU tar-1.15.90-1\n" + future + b" 1\n0 0 " + identity + b"\n",
                    b"GNU tar-1.35-2\n" + b"\0".join(
                        [future, b"1", b"0", b"0", b"0", *identity.split(), b"Yfile", b"", b"", b""])):
            with self.subTest(old=old):
                self.snap.write_bytes(old)
                self.tar("-gstate", "-cf", "a", "d")
                self.assertEqual(self.tar("-tf", "a"), b"d/\n")
                new = self.snap.read_bytes()
                self.assertTrue(new.startswith(b"GNU tar-1.35-2\n"))
                self.assertTrue(new.endswith(b"d\0Nfile\0\0\0"))

    def test_partial_backup(self):
        (self.d / "ok").write_bytes(b"keep")
        (self.d / "locked").write_bytes(b"secret")
        (self.d / "locked").chmod(0)
        for flags, operands, diagnostic in (
                (("-g", "state"), ("missing", "d/ok"), b"missing: Cannot stat"),
                (("-G",), ("d",), b"d/locked: Cannot open")):
            with self.subTest(flags=flags):
                run = subprocess.run([TAR, *flags, "-cf", "a", *operands],
                                     cwd=self.root, capture_output=True, timeout=5)
                self.assertEqual(run.returncode, 2, run.stderr)
                archive = (self.root / "a").read_bytes()
                self.assertEqual(len(archive), 10240)
                self.assertEqual(archive[-1024:], bytes(1024))
                self.assertIn(b"d/ok", self.tar("-tf", "a").splitlines())
                self.assertIn(diagnostic, run.stderr)
                self.assertFalse(self.snap.exists())

    def test_snapshot_commit(self):
        self.tar("-cg", "state", "-f", "a", "d")
        original = self.snap.read_bytes()
        self.tar("-cg", "state", "-f", "a", "d", "missing", status=2)
        self.assertEqual(self.snap.read_bytes(), original)
        self.tar("-cg", "state", "-f", "state", "d", status=2)
        self.assertEqual(self.snap.read_bytes(), original)
        for bad in (original[:-1], b"GNU tar-1.35-2\n1\x001000000000\0"):
            self.snap.write_bytes(bad)
            self.tar("-cg", "state", "-f", "a", "d", status=2, error=b"snapshot")
            self.assertEqual(self.snap.read_bytes(), bad)

    def test_renamed_directory(self):
        (self.d / "before").mkdir()
        (self.d / "before/file").write_bytes(b"unchanged")
        self.tar("-cg", "state", "-f", "base", "d")
        (self.d / "before").rename(self.d / "after")
        self.tar("-cg", "state", "-f", "delta", "d")
        self.assertIn(b"Rd/before\0Td/after\0", (self.root / "delta").read_bytes())
        self.assertEqual(self.tar("-tf", "delta"), b"d/\nd/after/\n")
        (self.root / "out").mkdir()
        for level in ("base", "delta"):
            self.tar("-xGf", level, "-C", "out")
        self.assertEqual((self.root / "out/d/after/file").read_bytes(), b"unchanged")

    def test_operand_order_and_append(self):
        (self.d / "z").touch()
        (self.d / "sub").mkdir()
        (self.d / "sub/a").touch()
        self.tar("-Gcf", "base", "d/z", "d")
        self.assertEqual(self.tar("-tf", "base"), b"d/\nd/sub/\nd/z\nd/z\nd/sub/a\n")
        self.tar("-Grf", "extra", "d")
        self.assertEqual(sorted(self.tar("-tf", "extra").splitlines()),
                         [b"d/sub/a", b"d/z"])

    def test_type_changes(self):
        (self.d / "first").mkdir()
        (self.d / "first/child").touch()
        (self.d / "second").touch()
        self.tar("-cg", "state", "-f", "base", "d")
        (self.d / "first/child").unlink()
        (self.d / "first").rmdir()
        (self.d / "first").write_bytes(b"new")
        (self.d / "second").unlink()
        (self.d / "second").mkdir()
        self.tar("-cg", "state", "-f", "delta", "d")
        (self.root / "out").mkdir()
        for level in ("base", "delta"):
            self.tar("-xGf", level, "-C", "out")
        self.assertEqual((self.root / "out/d/first").read_bytes(), b"new")
        self.assertTrue((self.root / "out/d/second").is_dir())

    def test_large_backup(self):
        for i in range(120):
            sub = self.d / f"{i:03}"
            sub.mkdir()
            for j in range(500):
                (sub / f"file-{j:06}.txt").touch()
        with self.subTest(tree="many directories"):
            self.tar("-Gcf", "a", "--numeric-owner", "d")
            members = self.tar("-tf", "a").splitlines()
            self.assertEqual(len(members), 60121)
            self.assertEqual(members[-1], b"d/119/file-000499.txt")

        big = self.root / "big"
        big.mkdir()
        for i in range(5000):
            (big / f"{i:0220}").touch()
        with self.subTest(tree="one large inventory"):
            self.tar("-gstate", "-cf", "base", "--numeric-owner", "big")
            self.assertEqual(len(self.tar("-tf", "base").splitlines()), 5001)
            self.tar("-gstate", "-cf", "delta", "--numeric-owner", "big")
            self.assertEqual(self.tar("-tf", "delta"), b"big/\n")

    def test_large_dumpdir(self):
        inventory = b"".join(b"Yfile-%06d.txt\0" % i for i in range(70000)) + b"\0"
        fixture = Path(__file__).with_name("suite") / "inputs/inc-list.in"
        stream = directory_record(inventory)[:-1024] + fixture.read_bytes()[1024:]
        for flag in ("-tf", "-tGf", "-tGvvf"):
            with self.subTest(flag=flag):
                listing = self.tar(flag, "-", "--numeric-owner", data=stream)
                if flag == "-tGvvf":
                    self.assertIn(b"Y file-069999.txt\n", listing)
                    self.assertTrue(listing.endswith(b" d/sub/a\n"))
                else:
                    self.assertEqual(listing, b"d/\nd/sub/\nd/b\nd/z\nd/sub/a\n")
        self.tar("-tf", "-", data=stream[:1024], status=2, error=b"Unexpected EOF")

    def test_directory_time_after_late_child(self):
        # The d/b member separates the d/sub header from its child d/sub/a.
        fixture = Path(__file__).with_name("suite") / "inputs/inc-restore.in"
        self.tar("-xGf", "-", data=fixture.read_bytes())
        self.assertEqual((self.d / "sub/a").read_bytes(), b"A")
        self.assertEqual(int((self.d / "sub").stat().st_mtime), 946684800)

    def test_cycle(self):
        for name in ("a", "b"):
            (self.d / name).mkdir()
            (self.d / name / name).touch()
        self.tar("-xGf", "-", data=directory_record(
            b"Da\0Db\0Xd\0Rd/a\0T\0Rd/b\0Td/a\0R\0Td/b\0\0"))
        self.assertTrue((self.d / "a/b").exists())
        self.assertTrue((self.d / "b/a").exists())

    def test_reject_before_purge(self):
        (self.d / "keep").touch()
        (self.root / "outside").mkdir()
        (self.root / "outside/safe").mkdir()
        (self.d / "link").symlink_to("../outside")
        for commands in (b"Nbad\0", b"N..\0\0", b"R../safe\0Td/b\0\0",
                         b"Rd/link/safe\0Td/b\0\0", b"Xd\0\0", b"Tbad\0\0"):
            self.tar("-xGf", "-", data=directory_record(commands), status=2,
                     error=b"dumpdir")
            self.assertTrue((self.d / "keep").exists())
            self.assertTrue((self.root / "outside/safe").is_dir())

    def test_failed_replacement_keeps_directory_attributes(self):
        (self.d / "keep").touch()
        self.d.chmod(0o711)
        header = self.tar("-cf", "-", "d")[:512]
        (self.root / "f").touch()
        data = self.tar("-cf", "-", "--transform=s/f/d/", "f")
        self.d.chmod(0o755)
        self.tar("-xpf", "-", data=header + data, status=2, error=b"d: Cannot open: File exists")
        self.assertEqual(self.d.stat().st_mode & 0o777, 0o711)


if __name__ == "__main__":
    unittest.main()
