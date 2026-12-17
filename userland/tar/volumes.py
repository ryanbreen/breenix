"""Exercise Breenix tar across volume changes on a byte-oriented filesystem."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TAR = Path(sys.argv.pop(1)).resolve()


class Volumes(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.data = bytes(range(251)) * 131
        (self.root / "member").write_bytes(self.data)

    def tar(self, *args, data=b"", status=0):
        result = subprocess.run([TAR, *args], input=data, cwd=self.root,
                                capture_output=True, timeout=5)
        self.assertEqual(result.returncode, status, (args, result.stderr))
        return result

    def test_label_limits(self):
        # GNU tar 1.35 checks the byte limit before opening the first tape.
        (self.root / "small").write_bytes(b"x")
        archive = self.root / "out"
        for options, limit in [([], 99), (["-M"], 81)]:
            with self.subTest(limit=limit):
                args = ["-c", "--format=gnu", *options, "-fout", "-V"]
                self.tar(*args, "L" * limit, "small")
                label = b"L" * (limit + 1)
                archive.write_bytes(b"keep")
                p = self.tar(*args, label, "small", status=2)
                self.assertEqual(archive.read_bytes(), b"keep")
                self.assertEqual(p.stderr, b"tar: %s: Volume label is too long (limit is %d bytes)\n"
                                 b"Try 'tar --help' or '/usr/bin/tar --usage' for more information.\n"
                                 % (label, limit))
        self.tar("-c", "--format=pax", "-V", "L" * 200, "-fout", "small")

    def test_numbered(self):
        (self.root / "n").write_bytes(b"17\n")
        hook = 'echo "part-$TAR_VOLUME" >&$TAR_FD'
        for fmt in ("gnu", "pax"):
            with self.subTest(fmt=fmt):
                self.tar("-cL10", "-V", b"raw\xff", "-fa", "-F", hook,
                         "--format", fmt, "--volno-file=n", "member")
                last = int((self.root / "n").read_bytes())
                self.assertGreater(last, 18)
                self.assertEqual(self.tar("--test-label", "-fa").stdout, b"raw\xff Volume 1\n")
                files = ["-fpart-%d" % i for i in range(18, last + 1)]
                self.assertEqual(self.tar("-xMO", "-Vraw?", "-fa", *files).stdout, self.data)
                (self.root / "n").write_bytes(b"17\n")

    def test_prompt(self):
        self.tar("cLf", "20", "a", "member", data=b"n b\n")
        self.assertEqual(self.tar("-xMOf", "a", data=b"n b\n").stdout, self.data)

    def test_wrong_volume(self):
        src = Path(__file__).parent / "suite/fixtures/volumes.json"
        first, second = [bytes.fromhex(e["hex"]) for e in json.loads(src.read_text())["entries"]]
        (self.root / "one").write_bytes(first)
        for start, pos in [(0, 0), (512, 0), (512, 134), (512, 379)]:
            with self.subTest(start=start, pos=pos):
                # GNU Tar Internals, V and M. Change label, name, size, or offset
                # without invalidating the checksum.
                raw = bytearray(second)
                raw[start + pos] ^= 1
                raw[start+148:start+156] = b" " * 8
                raw[start+148:start+156] = b"%06o\0 " % sum(raw[start:start+512])
                (self.root / "two").write_bytes(raw)
                p = self.tar("-xMO", "-Vset", "-fone", "-ftwo", status=2)
                self.assertIn(b"Volume" if not start else b"continuation", p.stderr)
                self.assertEqual(p.stdout, first[1024:])

    def test_reference_boundary(self):
        # GNU tar 1.35 marks the next member when the first tape ends
        # before its headers or immediately after the local pax header.
        (self.root / "tail").write_bytes(b"z" * 512)
        tapes = ["-b4", "-L8", "-fone", "-ftwo"]
        for fmt, size in [("gnu", 7680), ("pax", 6656), ("pax", 6144)]:
            with self.subTest(fmt=fmt, size=size):
                (self.root / "head").write_bytes(b"a" * size)
                subprocess.run(["/usr/bin/tar", "-c", "--format=" + fmt, *tapes,
                                "head", "tail"], cwd=self.root, check=True, timeout=5)
                second = self.root / "two"
                raw = bytearray(second.read_bytes())
                self.assertEqual(raw[156:157], b"M" if fmt == "gnu" else b"g")
                self.assertEqual(self.tar("-tM", *tapes).stdout, b"head\ntail\n")
                self.assertEqual(self.tar("-xMO", *tapes, "tail").stdout, b"z" * 512)

                # A valid checksum alone cannot authorize a different member.
                if fmt == "gnu":
                    raw[0] ^= 1
                    raw[148:156] = b" " * 8
                    raw[148:156] = b"%06o\0 " % sum(raw[:512])
                else:
                    raw[raw.index(b"filename=tail") + len(b"filename=")] ^= 1
                second.write_bytes(raw)
                p = self.tar("-xMO", *tapes, status=2)
                self.assertEqual(p.stdout, b"a" * size)
                self.assertIn(b"continuation", p.stderr)

    def test_boundary(self):
        (self.root / "head").write_bytes(bytes(3584))
        self.tar("-c", "-b4", "-L8b", "-fa", "-fb", "head")
        self.assertEqual(self.tar("-tM", "-fa", "-fb").stdout, b"head\n")
        self.assertEqual((self.root / "b").read_bytes(), bytes(2048))

    def test_script_bytes(self):
        hook = b'echo "vol\xff$TAR_VOLUME" >&$TAR_FD'
        self.tar("-c", "-L20", "-fa", "-F", hook, "member")
        self.assertEqual(self.tar("-xO", "-fa", "-F", hook).stdout, self.data)

    def test_directory_split(self):
        folder = self.root / "src"
        folder.mkdir()
        for i in range(12):
            (folder / (str(i) + "n" * 100)).touch()
        self.tar("-cG", "-b2", "-L1", "-fa", "-F", 'echo v$TAR_VOLUME >&$TAR_FD', "src")
        listing = self.tar("-tMG", "-fa", "-F", 'echo v$TAR_VOLUME >&$TAR_FD')
        self.assertEqual(len(listing.stdout.splitlines()), 13)

    def test_counter_collision(self):
        (self.root / "num").write_bytes(b"19\n")
        self.tar("-cM", "--volno-file=num", "-fnum", "member", status=2)
        self.assertEqual((self.root / "num").read_bytes(), b"19\n")

    def test_pax_parts(self):
        # GNU tar 1.35, five-volume pax capture. The part's local times
        # affect the space for payload and the position of the end marker.
        os.utime(self.root / "member", ns=(1, 1))
        parts = ["-f" + name for name in "abcde"]
        self.tar("-c", "--format=pax", "-Vset", "-L10", *parts, "member")
        second = (self.root / "b").read_bytes()
        self.assertIn(b"11 atime=0\n11 ctime=0\n", second[1536:2048])
        self.assertIn(b"GNU.volume.offset=30720\n", (self.root / "e").read_bytes()[512:1024])
        self.assertEqual(self.tar("-xMO", *parts).stdout, self.data)


if __name__ == "__main__":
    unittest.main()
