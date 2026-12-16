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

    def test_shared(self):
        (self.root / "list").write_text("old contents")
        self.find(".", "-maxdepth", "0", "-fprint", "list", "-fprintf", "list", "%f!")
        self.assertEqual((self.root / "list").read_bytes(), b".\n.!")
        with (self.root / "out").open("wb") as out:
            self.find(".", "-maxdepth", "0", "-fprint", "/dev/stdout", "-print", stdout=out)
        self.assertEqual((self.root / "out").read_bytes(), b".\n.\n")


if __name__ == "__main__":
    unittest.main()
