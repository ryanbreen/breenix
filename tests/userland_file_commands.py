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

    def test_shared_input(self):
        for skip in (0, 1):
            read, write = os.pipe()
            with self.subTest(skip=skip), os.fdopen(read, "rb") as reader:
                with os.fdopen(write, "wb") as writer:
                    writer.write(b"abcdef")
                result = self.command("dd", "bs=1", "count=2", f"skip={skip}",
                                      "status=none", stdin=reader)
                self.assertEqual(result.stdout, b"abcdef"[skip:skip + 2])
                self.assertEqual(reader.read(), b"abcdef"[skip + 2:])

    def test_open_directory_before_descent(self):
        Path("src/sub").mkdir(parents=True)
        child = Path("src/sub/f")
        child.touch(mode=0o600)
        Path("src/sub").chmod(0)
        result = self.command("chmod", "-Rv", "u+rwx", "src")
        self.assertTrue(child.stat().st_mode & 0o100)
        self.assertIn(b"'src'", result.stdout.splitlines()[0])

    def test_relative_link_parent(self):
        Path("out").mkdir()
        Path("f").touch()
        Path("out/f").write_bytes(b"keep")
        self.command("cp", "-fs", "f", "out", status=1)
        self.assertEqual(Path("out/f").read_bytes(), b"keep")
        self.command("cp", "-s", "f", "./link")
        self.assertTrue(Path("link").samefile("f"))

    def test_protected_move(self):
        Path("ro").write_bytes(b"precious")
        Path("ro").chmod(0o444)
        Path("new").write_bytes(b"replacement")
        master, slave = pty.openpty()
        try:
            os.write(master, b"n\n")
            result = self.command("mv", "new", "ro", stdin=slave, status=1)
            self.assertIn(b"overriding mode 0444 (r--r--r--)", result.stderr)
            self.assertEqual(Path("ro").read_bytes(), b"precious")
            self.command("mv", "-f", "new", "ro", stdin=slave)
            self.assertEqual(Path("ro").read_bytes(), b"replacement")
        finally:
            os.close(master)
            os.close(slave)

    def test_archive_snapshot(self):
        Path("old").write_bytes(b"yesterday")
        os.link("old", "snapshot")
        Path("new").write_bytes(b"today")
        self.command("cp", "-a", "new", "snapshot")
        self.assertEqual(Path("old").read_bytes(), b"yesterday")
        self.assertEqual(Path("snapshot").read_bytes(), b"today")

    def test_existing_hard_link(self):
        Path("a").write_bytes(b"content")
        for args in [("cp", "-al"), ("cp", "--remove-destination"), ("install",)]:
            with self.subTest(args=args):
                Path("b").unlink(missing_ok=True)
                os.link("a", "b")
                self.command(*args, "a", "b")
                self.assertEqual(Path("a").samefile("b"), "-al" in args)
                self.assertEqual(Path("b").read_bytes(), b"content")
        self.command("cp", "--remove-destination", "a", "./a", status=1)
        self.assertEqual(Path("a").read_bytes(), b"content")
