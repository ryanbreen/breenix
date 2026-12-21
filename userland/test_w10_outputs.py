"""Run with the command binaries in target/debug or the directory in BIN."""
import os
from pathlib import Path
import pty
import subprocess
import sys
import tempfile
import unittest


BIN = Path(os.environ.get("BIN", Path(__file__).parent / "target/debug")).resolve()


def run(command, *args, cwd=None):
    return subprocess.run([BIN / command, *args], cwd=cwd, capture_output=True,
                          text=True, timeout=10)


class Commands(unittest.TestCase):
    def test_summary(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            (root / "sub").mkdir()
            for i, name in enumerate(["a", "sub/a", "b", "c"]):
                (root / name).write_bytes(b"sand" if name == "c" else b"same")
                os.utime(root / name, (100 + i, 100 + i))
            dry = run("hardlink", "-cn", ".", cwd=root)
            self.assertEqual(dry.returncode, 0, dry.stderr)
            self.assertNotIn("Linking", dry.stdout)
            self.assertIn("Compared:                 0 xattrs\n"
                          "Compared:                 5 files\n", dry.stdout)
            filtered = run("hardlink", "-c", "-s", "5", ".", cwd=root)
            self.assertIn("Files:                    4\n", filtered.stdout)
            kept = (root / "b").stat().st_ino
            real = run("hardlink", "-cv", ".", cwd=root)
            self.assertIn(f"Linking {root}/b to {root}/a (-4 B)", real.stdout)
            self.assertEqual((root / "a").stat().st_ino, kept)

    def test_walk_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            locked = root / "locked"
            locked.mkdir(mode=0)
            for name in ["a", "b"]:
                (root / name).write_bytes(b"same")
            try:
                result = run("hardlink", "-qc", locked if os.geteuid() else root / "missing",
                             root / "a", root / "b")
            finally:
                locked.chmod(0o700)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(str(locked if os.geteuid() else root / "missing"), result.stderr)
            self.assertTrue((root / "a").samefile(root / "b"))

    def test_advice(self):
        for suffix in ("K", "KiB", "KB"):
            with self.subTest(suffix=suffix):
                result = run("fadvise", "-a", "willneeded", "-o", "1" + suffix,
                             "-l", "1" + suffix, __file__)
                self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(run("fadvise", "-a", "willneed", __file__).returncode, 1)
        self.assertEqual(run("fadvise", "-l", "9007199254740992K", __file__).returncode, 1)

    def test_process_group(self):
        # The PTY session leader must launch a child. Running setpgid
        # directly as the leader would satisfy both checks before exec.
        for foreground in (False, True):
            with self.subTest(foreground=foreground):
                pid, master = pty.fork()
                if pid == 0:
                    probe = ("import os, sys; "
                             "sys.exit(0 if os.getpid() == os.getpgrp() and "
                             "(os.tcgetpgrp(0) == os.getpgrp()) == "
                             f"{foreground} else 1)")
                    flags = ["-f"] if foreground else []
                    try:
                        result = subprocess.run([BIN / "setpgid", *flags,
                                                 sys.executable, "-c", probe], timeout=10)
                        os._exit(0 if result.returncode == 0 else 1)
                    except Exception:
                        os._exit(2)
                try:
                    self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]), 0)
                finally:
                    os.close(master)

    def test_width(self):
        self.assertEqual(run("bits", "-l", "-w", "131072", "131071").stdout, "131071\n")
        result = run("bits", "-w", "131073", "0")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stderr,
                         "bits: invalid --width: '131073': Numerical result out of range\n")
