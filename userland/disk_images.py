"""Check the bytes left by the G2 debug binaries on regular files."""
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib

BIN = Path(__file__).resolve().parent / "target/debug"


class DiskImages(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        # APFS rejects non-UTF-8 names. Exercise native bytes on other hosts.
        self.disk = self.root / ("disk" if sys.platform == "darwin" else os.fsdecode(b"disk\xfe"))
        with self.disk.open("wb") as f:
            f.truncate(40 << 20)

    def command(self, name, *args, data=b"", status=0):
        p = subprocess.run([BIN / name, *args, self.disk.name], cwd=self.root,
                           input=data, capture_output=True)
        self.assertEqual(p.returncode, status, (p.stdout, p.stderr))
        return p.stdout

    def read(self, offset, count):
        with self.disk.open("rb") as f:
            f.seek(offset)
            return f.read(count)

    def test_partition(self):
        self.command("sfdisk", data=b'label: gpt\n,4M,L\nstart=16384, size=8192, name="data"\n')
        for sector in [1, 81919]:
            h = bytearray(self.read(512 * sector, 92))
            self.assertEqual(h[:8], b"EFI PART")
            crc = int.from_bytes(h[16:20], "little")
            h[16:20] = bytes(4)
            self.assertEqual(zlib.crc32(h), crc)
            entries = self.read(int.from_bytes(h[72:80], "little") * 512, 16384)
            self.assertEqual(zlib.crc32(entries), int.from_bytes(h[88:92], "little"))
            self.assertEqual(struct.unpack_from("<QQ", entries, 32), (2048, 10239))
            self.assertEqual(entries[184:192], "data".encode("utf-16le"))
        dump = self.command("sfdisk", "-d")
        self.command("sfdisk", data=dump)
        self.assertEqual(self.command("sfdisk", "-d"), dump)
        before = self.read(0, 17408)
        self.command("sfdisk", data=b"2048,4096\n3000,1024\n", status=1)
        self.assertEqual(self.read(0, 17408), before)
        self.command("fdisk", data=b"o\nn\np\n1\n\n+1M\nt\n82\nw\n")
        self.assertEqual(self.read(450, 1), b"\x82")
        self.assertEqual(self.read(512, 8), bytes(8))
        self.assertIn(b"Linux swap", self.command("fdisk", "-l"))

    def test_repartition_gpt(self):
        self.command("sfdisk", "-q", data=b"label: gpt\n,10M,L\n")
        self.command("sfdisk", "-q", data=b'size=20M, attrs="LegacyBIOSBootable GUID:60"\n')
        self.assertEqual(self.read(512, 8), b"EFI PART")
        self.assertEqual(struct.unpack("<QQQ", self.read(1056, 24)),
                         (2048, 43007, (1 << 60) | 4))
        self.assertIn(b'attrs="LegacyBIOSBootable GUID:60"', self.command("sfdisk", "-d"))

    def test_fat(self):
        for name, bits, spc in [("mkfs-fat", 32, 1), ("mkfs-vfat", 16, 4), ("mkdosfs", 12, 32)]:
            self.command(name, "-F", str(bits), "-s", str(spc), "-n", "STORE")
            boot = self.read(0, 512)
            self.assertEqual(boot[13], spc)
            self.assertEqual(boot[510:], b"\x55\xaa")
            if bits == 32:
                self.assertEqual(boot, self.read(3072, 512))
            off = 36 if bits == 32 else 22
            length = int.from_bytes(boot[off:off + (4 if bits == 32 else 2)], "little")
            base = int.from_bytes(boot[14:16], "little")
            self.assertEqual(boot[82 if bits == 32 else 54:][:5], f"FAT{bits}".encode())
            self.assertEqual(self.read(512 * base, length * 512),
                             self.read(512 * (base + length), length * 512))
            self.assertEqual(self.read(512 * (base + 2 * length), 12), b"STORE      \x08")

    def test_default_fat(self):
        with self.disk.open("r+b") as f:
            f.truncate(100 << 20)
        self.command("mkfs-fat", "-n", "CAFÉ")
        self.assertEqual(self.read(13, 1), b"\x04")
        self.assertEqual(self.read(43, 16), b"CAF\x90       FAT16")

    def test_small_inode_request(self):
        self.command("mke2fs", "-b", "1024", "-N", "16")
        # The reserved inodes, root, and lost+found must fit in the first group.
        self.assertGreaterEqual(int.from_bytes(self.read(1064, 4), "little"), 11)
        self.command("e2fsck", "-fn")

    def test_broken_directory(self):
        self.command("mke2fs", "-b", "1024")
        table = int.from_bytes(self.read(2056, 4), "little")
        root = int.from_bytes(self.read(table * 1024 + 168, 4), "little")
        with self.disk.open("r+b") as f:
            f.seek(root * 1024)
            f.write(bytes(4))
        # Dropping a link would leave the missing dot entry unresolved.
        before = self.read(0, (root + 1) * 1024)
        self.command("e2fsck", "-fp", status=4)
        self.assertEqual(self.read(0, len(before)), before)

    def test_indexed_root(self):
        self.command("mke2fs", "-b", "1024")
        inode = int.from_bytes(self.read(2056, 4), "little") * 1024 + 128
        root = int.from_bytes(self.read(inode + 40, 4), "little") * 1024
        # Simulate an indexed root with slack and no recovery directory.
        with self.disk.open("r+b") as f:
            f.seek(inode + 32)
            f.write(struct.pack("<I", 0x1000))
            f.seek(root + 32)
            f.write(b"mist+found")
        before = self.read(0, root + 1024)
        self.command("e2fsck", "-fy", status=4)
        self.assertEqual(self.read(0, len(before)), before)

    def test_ext2(self):
        for name, size in [("mke2fs", 1024), ("mkfs-ext2", 4096)]:
            self.command(name, "-t", "ext2", "-m", "2.5", "-L", b"DATA\xfe",
                         "-b", str(size), "-N", "1200")
            sb = self.read(1024, 1024)
            nodes, blocks, reserve = struct.unpack_from("<III", sb)
            self.assertTrue(1200 <= nodes < 1300)
            self.assertEqual(blocks * size, self.disk.stat().st_size)
            self.assertEqual(reserve, blocks // 40)
            self.assertEqual(sb[120:125], b"DATA\xfe")
            self.command("e2fsck", "-fn")
            with self.disk.open("r+b") as f:
                f.seek(1036)
                f.write(bytes(4))
            self.command("e2fsck", "-fn", status=4)
            self.assertEqual(self.read(1036, 4), bytes(4))
            self.command("e2fsck", "-fp", status=1)
            self.assertEqual(self.read(1036, 4), sb[12:16])
            self.command("e2fsck", "-fy")


if __name__ == "__main__":
    unittest.main()
