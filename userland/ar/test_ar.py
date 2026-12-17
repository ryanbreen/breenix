"""Host checks for archive edits. Set AR to the built Breenix command."""

import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest


def symbol_object():
    fixture = Path(__file__).parent / "suite/fixtures/object.json"
    return bytearray.fromhex(json.loads(fixture.read_bytes())["entries"][0]["hex"])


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

    def test_extended_section_count(self):
        obj = symbol_object()
        # ELF64 gABI chapter 4. Extend the directory with null sections.
        count = 0xff00
        directory, = struct.unpack_from("<Q", obj, 40)
        struct.pack_into("<H", obj, 60, 0)
        struct.pack_into("<Q", obj, directory + 32, count)
        obj.extend(bytes(directory + count * 64 - len(obj)))
        (self.root / "large.o").write_bytes(obj)
        self.ar("rcs", "lib.a", "large.o")
        archive = (self.root / "lib.a").read_bytes()
        self.assertEqual(struct.unpack_from(">III", archive, 68), (2, 92, 92))
        self.assertEqual(archive[80:92], b"entry\0other\0")


if __name__ == "__main__":
    unittest.main()
