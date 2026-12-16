"""Run with python3 tests/review.py PATH_TO_GREP from the grep package."""
import os
from pathlib import Path
import pty
import select
import subprocess as sp
import sys
import tempfile
import unittest

GREP = Path(sys.argv.pop(1)).resolve()


class Grep(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir=".")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def check(self, args, data, out, status=0, err=b""):
        p = sp.run([GREP, *args], cwd=self.root, input=data, capture_output=True)
        self.assertEqual((p.returncode, p.stdout, p.stderr), (status, out, err))

    def test_output_alias(self):
        path = self.root / "data"
        path.write_bytes(b"cat\n")
        os.link(path, self.root / "alias")
        with path.open("ab") as out:
            # Bound the old implementation even if it reads its own writes.
            p = sp.run([GREP, "-m2", "cat", "alias"], cwd=self.root,
                       stdout=out, stderr=sp.PIPE)
        self.assertEqual((p.returncode, path.read_bytes()), (2, b"cat\n"))
        self.assertIn(b"alias: input file is also the output", p.stderr)


if __name__ == "__main__":
    unittest.main()
