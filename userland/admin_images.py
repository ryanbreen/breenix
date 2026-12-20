"""Check multi-group, FAT32, and failure paths on private regular images."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

BIN = Path(__file__).resolve().parent / "target/debug"


class Administration(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir=BIN)
        self.addCleanup(temp.cleanup)
        self.disk = Path(temp.name) / ("disk" if os.uname().sysname == "Darwin"
                                      else os.fsdecode(b"disk\xff"))
        with self.disk.open("wb") as f:
            f.truncate(40 << 20)

    def run_tool(self, name, *args, status=0):
        result = subprocess.run([BIN / name, *args], capture_output=True)
        self.assertEqual(result.returncode, status, (result.stdout, result.stderr))
        return result.stdout

    def read_at(self, pos, count):
        with self.disk.open("rb") as f:
            f.seek(pos)
            return f.read(count)

    def test_free_summary(self):
        self.run_tool("mkfs-msdos", "-F32", "-s1", self.disk)
        length = int.from_bytes(self.read_at(36, 4), "little")
        free = int.from_bytes(self.read_at(1000, 4), "little")
        with self.disk.open("r+b") as f:
            f.seek(1000)
            f.write((12345).to_bytes(4, "little"))
            for start in (32, 32 + length):
                f.seek(start * 512 + 12)
                f.write(b"\xff\xff\xff\x0f" * 2)
        self.assertIn(b"Free cluster summary wrong", self.run_tool(
            "fsck-fat", "-n", self.disk, status=1))
        self.assertEqual(self.read_at(1000, 4), (12345).to_bytes(4, "little"))
        self.run_tool("fsck-fat", "-a", self.disk, status=1)
        self.assertEqual(self.read_at(1000, 4), (free - 2).to_bytes(4, "little"))
        self.run_tool("fsck-fat", "-n", self.disk)

    def test_dirty(self):
        for width, offset in [(16, 37), (32, 65)]:
            self.run_tool("mkfs-msdos", f"-F{width}", "-s1" if width == 32 else "-s4", self.disk)
            with self.disk.open("r+b") as f:
                f.seek(offset)
                f.write(b"\x03")
            self.assertIn(b"Dirty bit is set", self.run_tool(
                "fsck-fat", "-n", self.disk, status=1))
            self.assertEqual(self.read_at(offset, 1), b"\x03")
            self.run_tool("fsck-fat", "-p", self.disk, status=1)
            self.assertEqual(self.read_at(offset, 1), b"\x02")

    def test_file_size(self):
        self.run_tool("mkfs-msdos", "-F16", "-s4", self.disk)
        length = int.from_bytes(self.read_at(22, 2), "little")
        root = (1 + 2 * length) * 512
        with self.disk.open("r+b") as f:
            for start in (1, 1 + length):
                f.seek(start * 512 + 4)
                f.write(b"\xff\xff")
            f.seek(root)
            f.write(b"FILE    TXT " + bytes(14) + b"\x02\0" + (50000).to_bytes(4, "little"))
        self.assertIn(b"/FILE.TXT", self.run_tool("fsck-fat", "-n", self.disk, status=1))
        self.assertEqual(self.read_at(root + 28, 4), (50000).to_bytes(4, "little"))
        self.run_tool("fsck-fat", "-y", self.disk, status=1)
        self.assertEqual(self.read_at(root + 28, 4), (2048).to_bytes(4, "little"))
        self.run_tool("fsck-fat", "-n", self.disk)
        with self.disk.open("r+b") as f:
            for start in (1, 1 + length):
                f.seek(start * 512 + 4)
                f.write(b"\x03\0\xff\xff")
        self.run_tool("fsck-fat", "-a", self.disk, status=1)
        for start in (1, 1 + length):
            self.assertEqual(self.read_at(start * 512 + 4, 4), b"\xff\xff\0\0")

    def test_interactive(self):
        import json
        fixture = Path(__file__).parent / "fsck-fat/suite/fixtures/lost.json"
        original = bytes.fromhex(json.loads(fixture.read_text())["entries"][0]["hex"])
        self.disk.write_bytes(original)
        for flags, answer in [(["-r"], b"2\n"), ([], b"1\n")]:
            result = subprocess.run([BIN / "fsck-fat", *flags, self.disk],
                                    input=answer, capture_output=True)
            self.assertEqual(result.returncode, 1)
            self.assertIn(b"1) Write changes", result.stdout)
            if flags:
                self.assertEqual(self.disk.read_bytes(), original)
        for offset in (512, 1024):
            self.assertEqual(self.read_at(offset, 6), b"\xf8\xff\xff\0\0\0")
        self.run_tool("fsck-fat", "-n", self.disk)

    def test_header(self):
        self.run_tool("mke2fs", "-b", "1024", self.disk)
        with self.disk.open("r+b") as f:
            for offset, data in [(352, b"\x02"), (584, (3054).to_bytes(4, "little")),
                                 (236, bytes(range(16)) + b"\x01")]:
                f.seek(1024 + offset)
                f.write(data)
        out = self.run_tool("dumpe2fs", "-h", self.disk)
        self.assertIn(b"Filesystem flags:         unsigned_directory_hash ", out)
        self.assertIn(b"Overhead clusters:        3054\n", out)
        self.assertIn(b"Default directory hash:   half_md4\n", out)
        self.assertIn(b"Directory Hash Seed:      00010203-0405-0607-0809-0a0b0c0d0e0f", out)
        import grp
        import pwd
        self.run_tool("tune2fs", "-u", "1", "-g", "1", self.disk)
        out = self.run_tool("tune2fs", "-l", self.disk)
        self.assertIn(f"1 (user {pwd.getpwuid(1).pw_name})".encode(), out)
        self.assertIn(f"1 (group {grp.getgrgid(1).gr_name})".encode(), out)

    def test_count(self):
        self.run_tool("mke2fs", self.disk)
        self.run_tool("tune2fs", "-c", "16000", self.disk)
        for count in ("16001", "20000", "65535"):
            self.run_tool("tune2fs", "-c", count, self.disk, status=1)
        self.assertEqual(self.read_at(1078, 2), (16000).to_bytes(2, "little"))

    def test_last_check(self):
        self.run_tool("mke2fs", self.disk)
        for digits, time in [("", "00:00:00"), ("13", "13:00:00"),
                             ("1345", "13:45:00"), ("134556", "13:45:56")]:
            out = self.run_tool("tune2fs", "-T", "20241220" + digits, self.disk)
            expected = f"Fri Dec 20 {time} 2024".encode()
            self.assertIn(expected, out)
            self.assertIn(expected, self.run_tool("dumpe2fs", "-h", self.disk))

    def test_groups(self):
        self.run_tool("mke2fs", "-b", "1024", self.disk)
        out = self.run_tool("dumpe2fs", self.disk)
        self.assertIn(b"\n\nGroup 0:", out)
        self.assertIn(b"\nGroup 4:", out)
        self.assertNotIn(b"\n\nGroup 1:", out)

    def test_ext2(self):
        self.run_tool("mke2fs", "-b", "1024", self.disk)
        self.run_tool("e2label", self.disk, b"volume\xff")
        self.assertEqual(self.run_tool("e2label", self.disk), b"volume\xff\n")
        self.assertEqual(self.read_at(8193 * 1024 + 120, 7), b"volume\xff")
        before = self.read_at(1024, 1024)
        self.run_tool("tune2fs", "-L", "BAD", "-m", "101", self.disk, status=1)
        self.assertEqual(self.read_at(1024, 1024), before)
        self.assertIn(b"4:32769:", self.run_tool("dumpe2fs", "-g", self.disk))
        self.assertIn(b"Num. free extent: 5\n", self.run_tool("e2freefrag", self.disk))

    def test_fat32(self):
        self.run_tool("mkfs-msdos", "-F32", "-s1", "-n", "OLD", self.disk)
        self.run_tool("fatlabel", self.disk, "NEW")
        self.assertEqual(self.read_at(0, 512), self.read_at(3072, 512))
        self.assertEqual(self.read_at(71, 11), b"NEW        ")
        self.assertEqual(self.run_tool("dosfslabel", self.disk), b"NEW\n")
        self.assertIn(b"1 files, 1/", self.run_tool("fsck-fat", "-n", self.disk))
        with self.disk.open("r+b") as f:
            f.seek(32 * 512 + 8)
            f.write(b"\x02\0\0\0")
        before = self.read_at(0, 1 << 20)
        self.run_tool("fsck-fat", "-a", self.disk, status=1)
        self.assertEqual(before, self.read_at(0, 1 << 20))

    def test_recover_two_chains(self):
        self.run_tool("mkfs-msdos", "-F16", "-s4", self.disk)
        length = int.from_bytes(self.read_at(22, 2), "little")
        with self.disk.open("r+b") as f:
            for start in (1, 1 + length):
                f.seek(start * 512 + 4)
                f.write(b"\xff\xff\xff\xff")
        self.run_tool("fsck-fat", "-a", self.disk, status=1)
        root = (1 + 2 * length) * 512
        self.assertEqual(self.read_at(root, 11), b"FSCK0000REC")
        self.assertEqual(self.read_at(root + 32, 11), b"FSCK0001REC")
        self.assertIn(b"2 files, 2/", self.run_tool("fsck-fat", "-n", self.disk))


if __name__ == "__main__":
    unittest.main()
