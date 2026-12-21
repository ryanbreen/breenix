"""Offline tests for changes to classic ext2 images."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent
TOOLS = ROOT / "target/debug"


class Repair(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.disk = self.root / "disk"
        fixture = ROOT / "e2label/suite/fixtures/image.json"
        self.original = bytes.fromhex(json.loads(fixture.read_bytes())["entries"][0]["hex"])
        self.disk.write_bytes(self.original)

    def command(self, name, *args, success=True):
        p = subprocess.run([TOOLS / name, *args], cwd=self.root, capture_output=True)
        self.assertEqual(p.returncode == 0, success, p.stderr)
        return p.stdout

    def test_inline_link(self):
        image = bytearray(self.original)
        inode = 5 * 1024 + 10 * 128
        image[inode:inode + 8] = bytes.fromhex("ffa1000006000000")
        image[inode + 40:inode + 46] = b"target"
        self.disk.write_bytes(image)
        self.assertIn(b'Fast link dest: "target"\n', self.command("debugfs", "-R", "stat <11>", "disk"))
        self.assertEqual(self.command("debugfs", "-R", "cat <11>", "disk"), b"target")
        self.command("debugfs", "-R", "dump <11> dest", "disk")
        self.assertEqual((self.root / "dest").read_bytes(), b"target")
        self.assertEqual(self.command("debugfs", "-R", "blocks <11>", "disk"), b"\n")

    def test_indirect_stat(self):
        image = bytearray(self.original)
        image[1112:1114] = (256).to_bytes(2, "little")
        inode = 5 * 1024 + 2 * 256
        image[inode:inode + 8] = bytes.fromhex("a481000000500000")
        image[inode + 128] = 32
        image[inode + 156] = 7
        for i in range(13):
            pos = inode + 40 + i * 4
            image[pos] = 8 + i
        for i in range(8):
            image[20 * 1024 + i * 4] = 21 + i
        self.disk.write_bytes(image)
        stat = self.command("debugfs", "-R", "stat <3>", "disk")
        self.assertIn(b"Version: 0x00000000:00000000", stat)
        self.assertIn(b"Project:     7", stat)
        self.assertIn(b"crtime: 0x00000000:00000000", stat)
        self.assertIn(b"Size of extra inode fields: 32", stat)
        self.assertIn(b"(0-11):8-19, (IND):20, (12-19):21-28\nTOTAL: 21", stat)

    def test_plain_listing(self):
        image = bytearray(self.original)
        pos = 7 * 1024
        for name, length in [(b".", 12), (b"..", 12), (b"lost+found", 20),
                             (b"file", 12), (b"link", 12), (b"sub", 956)]:
            image[pos:pos + 8] = bytes([2, 0, 0, 0, length % 256, length // 256, len(name), 2])
            image[pos + 8:pos + 8 + len(name)] = name
            pos += length
        self.disk.write_bytes(image)
        self.assertEqual(self.command("debugfs", "-R", "ls /", "disk"),
                         b" 2  (12) .    2  (12) ..    2  (20) lost+found    2  (12) file   \n"
                         b" 2  (12) link    2  (956) sub   \n")

    def test_request_error(self):
        for args, script in [(["-R", "stat /missing"], b""),
                             (["-w", "-f", "-"], b"ssv volume_name NEW\nstat /missing\ntesti <2>\n")]:
            p = subprocess.run([TOOLS / "debugfs", *args, self.disk], input=script, capture_output=True)
            self.assertEqual(p.returncode, 0, p.stderr)
            self.assertTrue(p.stderr.endswith(b"/missing: File not found by ext2_lookup \n"))
        self.assertIn(b"Inode 2 is marked in use", p.stdout)
        self.assertEqual(self.disk.read_bytes()[1144:1148], b"NEW\0")

    def test_minimum(self):
        self.command("resize2fs", "disk", "512")
        self.assertEqual(self.command("resize2fs", "-P", "disk"),
                         b"Estimated minimum size of the filesystem: 57\n")
        # Allocate blocks 8 through 28, as for a 20-block file and its indirect block.
        image = bytearray(self.disk.read_bytes())
        image[3072:3076] = ((1 << 28) - 1).to_bytes(4, "little")
        image[1036:1040] = (512 - 29).to_bytes(4, "little")
        image[2060:2062] = (512 - 29).to_bytes(2, "little")
        self.disk.write_bytes(image)
        self.command("resize2fs", "-M", "disk")
        self.assertEqual(self.disk.stat().st_size, 57 * 1024)

    def test_undo_and_mismatch(self):
        self.command("debugfs", "-w", "-z", "log", "-R", b"set_super_value volume_name A\xff", "disk")
        changed = self.disk.read_bytes()
        self.assertEqual(changed[1144:1147], b"A\xff\0")
        self.command("e2undo", "-n", "log", "disk")
        self.assertEqual(self.disk.read_bytes(), changed)
        self.disk.write_bytes(self.original)
        self.command("e2undo", "log", "disk", success=False)
        self.assertEqual(self.disk.read_bytes(), self.original)
        self.disk.write_bytes(changed)
        record = (self.root / "log").read_bytes()
        (self.root / "broken").write_bytes(record[:-1] + bytes([record[-1] ^ 1]))
        self.command("e2undo", "broken", "disk", success=False)
        self.assertEqual(self.disk.read_bytes(), changed)
        self.command("e2undo", "log", "disk")
        self.assertEqual(self.disk.read_bytes(), self.original)

    def test_resize_preserves_data_and_rejects_used_tail(self):
        self.command("resize2fs", "disk", "24K", success=False)
        self.assertEqual(self.disk.read_bytes(), self.original)
        self.command("resize2fs", "-f", "disk", "24K")
        small = self.disk.read_bytes()
        self.assertEqual(len(small), 24 * 1024)
        self.assertEqual(int.from_bytes(small[1028:1032], "little"), 24)
        self.assertEqual(int.from_bytes(small[1036:1040], "little"), 16)
        self.command("resize2fs", "-f", "disk", "7", success=False)
        self.assertEqual(self.disk.read_bytes(), small)
        self.command("resize2fs", "disk", "32")
        grown = self.disk.read_bytes()
        self.assertEqual(len(grown), len(self.original))
        self.assertEqual(grown[2048:8192], self.original[2048:8192])

    def test_sparse_clone(self):
        self.disk.write_bytes(self.original[:-4] + b"junk")
        self.command("e2image", "-ra", "disk", "clone")
        self.assertEqual((self.root / "clone").read_bytes(), self.original)
        self.command("e2image", "-r", "disk", "disk", success=False)
        self.assertTrue(self.disk.read_bytes().endswith(b"junk"))


if __name__ == "__main__":
    unittest.main()
