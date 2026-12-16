"""Run with python3 test_find.py /path/to/find on a byte-preserving filesystem."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

FIND = Path(sys.argv.pop(1)).resolve()


class Find(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def find(self, *args, **options):
        return subprocess.run([FIND, *args], cwd=self.root, check=True,
                              stdout=options.get("stdout", subprocess.PIPE)).stdout

    def test_ancestor(self):
        folder = self.root / os.fsdecode(b"caf\xe9")
        folder.mkdir()
        (folder / "notes.keep").touch()
        (folder / "junk.tmp").touch()
        self.find(".", "-type", "f", "!", "-name", "*.keep", "-delete")
        self.assertEqual([p.name for p in folder.iterdir()], ["notes.keep"])
        self.assertEqual(self.find(".", "-type", "f", "-printf", "%f"), b"notes.keep")


if __name__ == "__main__":
    unittest.main()
