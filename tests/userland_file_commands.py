"""Run as an ordinary user with the built userland binaries in USERLAND_BIN."""
import os
import pty
import subprocess
import tempfile
import unittest
from pathlib import Path


BIN = Path(os.environ["USERLAND_BIN"]).resolve()


class FileCommands(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(tmp.name)

    def command(self, name, *args, status=0, **kwargs):
        result = subprocess.run([BIN / name, *args], capture_output=True, timeout=5, **kwargs)
        self.assertEqual(result.returncode, status, result.stderr)
        return result

    def test_link_over_target(self):
        for args in [("mv",), ("cp", "-P"), ("cp", "-a")]:
            with self.subTest(args=args), tempfile.TemporaryDirectory(dir=".") as root:
                target = Path(root, "solo")
                target.write_bytes(b"solo")
                link = Path(root, "link")
                link.symlink_to("solo")
                self.command(*args, link, target, status=1)
                self.assertEqual(target.read_bytes(), b"solo")
                self.assertTrue(link.is_symlink())

    def test_dot_operand(self):
        Path("src").mkdir()
        Path("out").mkdir()
        Path("src/.hidden").write_bytes(b"new")
        Path("out/.hidden").write_bytes(b"old")
        self.command("cp", "-r", "src/.", "out")
        self.assertEqual(Path("out/.hidden").read_bytes(), b"new")
        self.assertFalse(Path("out/src").exists())
