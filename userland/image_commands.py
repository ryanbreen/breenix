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

    def fat(self, version):
        b = bytearray(65536)
        b[0] = 235
        b[12:17] = bytes([2, 2, 1, 0, 1])
        b[19] = 128
        pos = 82 if version == 32 else 54
        if version == 32:
            b[36] = 1
            b[44] = 2
        else:
            b[17] = 16
            b[22] = 1
        b[pos - 16] = 41
        b[pos - 11:pos] = b"BOOT       "
        b[pos:pos + 8] = f"FAT{version}   ".encode()
        b[510:512] = b"\x55\xaa"
        b[1024:1036] = b"MYDISK     \x08"
        self.disk.write_bytes(b)
        return pos

    def test_fat_erase(self):
        for version in (12, 16, 32):
            pos = self.fat(version)
            preview = self.command("wipefs", "-an", "disk")
            self.assertEqual(preview.count(b"(vfat)"), 3)
            expected = bytearray(self.disk.read_bytes())
            expected[pos:pos + 8] = bytes(8)
            expected[0] = expected[510] = expected[511] = 0
            self.assertEqual(self.command("wipefs", "-a", "disk"), preview)
            self.assertTrue(self.disk.read_bytes() == expected)

    def test_tags(self):
        for version in (12, 16, 32):
            self.fat(version)
            tags = self.command("blkid", "-p", "-o", "export", "disk").splitlines()
            self.assertIn(b"LABEL=MYDISK", tags)
            self.assertIn(b"LABEL_FATBOOT=BOOT", tags)
            self.assertIn(b"FSBLOCKSIZE=1024", tags)
            self.assertEqual(b"SEC_TYPE=msdos" in tags, version != 32)
            self.assertFalse(any(t.startswith(b"FSLASTBLOCK=") for t in tags))
        b = bytearray(34816)
        b[32769:32774] = b"CD001"
        b[32848] = 17
        self.disk.write_bytes(b)
        self.assertIn(b'FSSIZE="34816"', self.command("blkid", "-p", "disk"))
        b = bytearray(2048)
        b[1080:1082] = b"\x53\xef"
        b[1116] = 4
        self.disk.write_bytes(b)
        self.assertIn(b'SEC_TYPE="ext2"', self.command("blkid", "disk"))

    def test_encoding(self):
        b = bytearray(2048)
        b[1080:1082] = b"\x53\xef"
        label = b'a"b\\c$d\xc3\xa9'
        b[1144:1144 + len(label)] = label
        self.disk.write_bytes(b)
        self.assertIn(rb'LABEL="a\"b\\c$dM-CM-)"', self.command("blkid", "disk"))
        self.assertIn(rb'LABEL=a\"b\\c\$dM-CM-)', self.command("blkid", "-o", "export", "disk"))
        self.assertEqual(self.command("blkid", "-s", "LABEL", "-o", "value", "disk"), label + b"\n")

    def test_helpers(self):
        self.disk.write_bytes(bytes(2048))
        for name in ("mkfs.ext2", "mkfs.vfat", "fsck.ext2"):
            helper = self.root / name
            helper.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\n')
            helper.chmod(0o700)
        for tool, kind, args, expected in (
                ("mkfs", "ext2", "-L data disk", "-L data -- disk"),
                ("mkfs", "vfat", "-F 32 -n LABEL disk", "-F 32 -n LABEL -- disk"),
                ("mkfs", "vfat", "disk 64", "-- disk 64"),
                ("fsck", "ext2", "-T -p disk", "-p -- disk"),
                ("fsck", "ext2", "-T disk -- -b 8193", "-b 8193 -- disk")):
            with self.subTest(args=args):
                self.assertEqual(self.command(tool, "-t", kind, *args.split()).split(),
                                 expected.encode().split())
        (self.root / "table").write_text("gone /d ext2 rw,nofail 0 2\n")
        self.assertEqual(self.command("fsck", "-AT"), b"")

    def test_minix_writes(self):
        import json
        import pty

        for tool, flags in (("mkfs", ["-t", "minix"]), ("mkfs-minix", ["-2"])):
            self.disk.write_bytes(bytes(65536))
            self.command(tool, *flags, "disk")
            self.command("fsck-minix", "-f", "disk")

        suite = BIN.parents[1] / "fsck-minix/suite"
        fixture = json.loads((suite / "fixtures/bad.json").read_text())
        bad = bytes.fromhex(fixture["entries"][0]["hex"])
        expected = bytearray(bad)
        expected[1042:1044] = b"\1\0"
        expected[4109] = 2
        self.disk.write_bytes(bad)
        self.command("fsck", "-Tn", "disk", status=4)
        self.assertTrue(self.disk.read_bytes() == bad)
        self.command("fsck", "-Ty", "disk", status=3)
        self.assertTrue(self.disk.read_bytes() == expected)

        self.disk.write_bytes(bad)
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        os.write(master, b"y\n")
        result = subprocess.run([BIN / "fsck-minix", "-r", "disk"], cwd=self.root,
                                stdin=slave, stdout=slave, timeout=5)
        self.assertEqual(result.returncode, 3)
        self.assertTrue(self.disk.read_bytes() == expected)
