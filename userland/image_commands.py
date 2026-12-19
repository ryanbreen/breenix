"""Run against the six debug binaries with python3 -m unittest image_commands."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

BIN = Path(__file__).resolve().parent / "target/debug"


class Images(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir=BIN)
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.disk = self.root / "disk"

    def command(self, name, *args, status=0):
        p = subprocess.run([BIN / name, *args], cwd=self.root, capture_output=True,
                           env=dict(os.environ, PATH=str(self.root), FSTAB_FILE="table"))
        self.assertEqual(p.returncode, status, (p.stdout, p.stderr))
        return p.stdout

    def test_partition(self):
        for gpt in (False, True):
            b = bytearray(65536)
            b[450] = 238 if gpt else 131
            b[510:512] = b"\x55\xaa"
            if gpt:
                for offset in (512, len(b) - 512):
                    b[offset:offset + 8] = b"EFI PART"
            self.disk.write_bytes(b)
            self.command("wipefs", "-a", "disk")
            self.assertTrue(self.disk.read_bytes() == b)
