"""Run on Linux as an ordinary user with the built userland binaries in USERLAND_BIN."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

BIN = Path(os.environ["USERLAND_BIN"]).resolve()


class Files(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def command(self, name, *args, status=0, **kwargs):
        result = subprocess.run([BIN / name, *args], cwd=self.root,
                                capture_output=True, timeout=10, **kwargs)
        self.assertEqual(result.returncode, status, result.stderr)
        return result

    def test_ln_symbolic_alias(self):
        src = self.root / "conf"
        src.write_bytes(b"precious")
        (self.root / "d").mkdir()
        (self.root / "alias").symlink_to("conf")
        for args in [(src, "."), ("./conf", "conf"), ("d/../conf", "conf"), ("alias", "conf")]:
            with self.subTest(args=args):
                self.command("ln", "-sf", *args, status=1)
                self.assertFalse(src.is_symlink())
                self.assertEqual(src.read_bytes(), b"precious")
        # A backup must not replace the source either.
        saved = self.root / "conf~"
        saved.write_bytes(b"saved")
        self.command("ln", "-sb", "./conf~", "conf", status=1)
        self.assertEqual(saved.read_bytes(), b"saved")
        # Another link to the same inode is a different entry.
        os.link(src, self.root / "other")
        self.command("ln", "-sf", "conf", "other")
        self.assertTrue((self.root / "other").is_symlink())
        self.assertEqual(src.read_bytes(), b"precious")

    def test_ln_existing_hard_link(self):
        src = self.root / "a"
        src.write_bytes(b"a")
        for _ in range(2):
            self.command("ln", "-f", "a", "b")
            self.assertTrue(src.samefile(self.root / "b"))
        self.assertEqual(sorted(os.listdir(self.root)), ["a", "b"])
        self.command("ln", "-f", "a", "./a", status=1)
        self.assertEqual(src.read_bytes(), b"a")


if __name__ == "__main__":
    unittest.main()
