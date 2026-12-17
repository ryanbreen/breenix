"""Host checks for archive edits. Set AR to the built Breenix command."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class Archive(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)

    def ar(self, *args):
        return subprocess.check_output([Path(os.environ["AR"]).resolve(), *args], cwd=self.root)

    def test_replace_each_original_once(self):
        for directory in ("one", "two"):
            (self.root / directory).mkdir()
            (self.root / directory / "util.o").write_bytes(directory.encode())
        for initial in range(3):
            archive = f"lib{initial}.a"
            if initial:
                self.ar("qc", archive, *(["two/util.o"] * initial))
            self.ar("rc", archive, "one/util.o", "two/util.o")
            with self.subTest(initial=initial):
                self.assertEqual(self.ar("p", archive), b"onetwo")


if __name__ == "__main__":
    unittest.main()
