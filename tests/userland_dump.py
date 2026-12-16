"""Set BREENIX_BIN to the host binary directory and run python3 -m unittest tests/userland_dump.py."""
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest

BIN = Path(os.environ["BREENIX_BIN"]).resolve()
USERLAND = Path(__file__).resolve().parents[1] / "userland"


class Commands(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir=BIN)
        self.addCleanup(tmp.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(tmp.name)

    def invoke(self, cmd, data=b"", *, status=0, errors=(), extra=(), umask=-1):
        program, *args = cmd.split()
        p = subprocess.run([BIN / program, *args, *extra], input=data,
                           capture_output=True, umask=umask)
        self.assertEqual(p.returncode, status, p.stderr)
        for error in errors:
            self.assertIn(error, p.stderr)
        return p.stdout

    def test_reverse_rejects_incompatible_modes(self):
        for mode in ["-b", "-e", "-i"]:
            with self.subTest(mode=mode):
                self.invoke(f"xxd -r {mode}", data=b"00000000: 01000001\n", status=255,
                            errors=(b"cannot revert this type of hexdump",))

    def test_reverse_preserves_prefix(self):
        self.assertEqual(self.invoke("xxd -r", data=b"00000000: 61\n00000000: 62\n",
                                     status=5), b"a")

    def test_mixed(self):
        for name in "abcd":
            Path(name).write_bytes(name.encode() + b"\r\n")
        self.invoke("dos2unix -n c e -o a b -n d f")
        self.assertEqual([Path(n).read_bytes() for n in "abcdef"],
                         [b"a\n", b"b\n", b"c\r\n", b"d\r\n", b"c\n", b"d\n"])
        self.invoke("unix2dos a -n c -o b", status=1)
        self.assertEqual(Path("a").read_bytes(), b"a\n")

    def check_files(self, program, case, expected):
        suite = USERLAND / program / "suite"
        cases = json.loads((suite / "manifest.json").read_text())["cases"]
        spec = next(item for item in cases if item["id"] == case)
        fixture = suite / "fixtures" / (spec["fixture"] + ".json")
        for entry in json.loads(fixture.read_text())["entries"]:
            Path(entry["path"]).write_bytes(entry["text"].encode())
        result = subprocess.run([BIN / program, *spec["argv"]], capture_output=True)
        self.assertEqual({p.name: p.read_bytes() for p in Path.cwd().iterdir()}, expected)
        golden = suite / "golden" / case
        self.assertEqual(result.returncode, int(golden.with_suffix(".status").read_text()))
        self.assertEqual(result.stdout, golden.with_suffix(".out").read_bytes())
        self.assertEqual(result.stderr, golden.with_suffix(".err").read_bytes().replace(
            b"{prog}", program.encode()))

    def test_force(self):
        self.check_files("dos2unix", "force", {"photo.bin": b"\0\1B\r\nC\n",
                                               "notes.txt": b"notes.txt\n"})

    def test_safe(self):
        self.check_files("unix2dos", "safe", {"first.bin": b"\0\1B\r\nC\r\n",
                                              "photo.bin": b"\0\1B\r\nC\n"})

    def test_binary_controls(self):
        job = Path("job.pcl")
        for program, ending in [("dos2unix", b"\r\n"), ("unix2dos", b"\n")]:
            for control in (b"\a", b"\b", b"\v", b"\x1b"):
                with self.subTest(program=program, control=control):
                    original = b"Invoice" + ending + control + b"E"
                    job.write_bytes(original)
                    self.invoke(program + " job.pcl")
                    self.assertEqual(job.read_bytes(), original)

    def test_bom(self):
        self.check_files("dos2unix", "bom", {"a": b"\xef\xbb\xbfa\n", "b": b"b\n"})

    def test_permissions(self):
        Path("src").write_bytes(b"a\r\n")
        Path("src").chmod(0o765)
        Path("dst").touch()
        self.invoke("dos2unix -n src dst", umask=0o027)
        self.assertEqual(Path("dst").stat().st_mode & 0o777, 0o740)

    def test_float(self):
        data = struct.pack("<4f", 1.5, 1e-10, 3.4e38, 2)
        self.assertEqual(self.invoke("od -An -f", data),
                         b"             1.5           1e-10         3.4e+38               2\n")
        data = struct.pack("<2d", -1e300, float("nan"))
        self.assertEqual(self.invoke("od -An -F", data).split(), [b"-1e+300", b"nan"])

    def test_high_bytes(self):
        self.assertEqual(self.invoke("od -An -w2 -tcz", b"\xc3\xa9"), b" 303 251  >..<\n")

    def test_trailing_open_error(self):
        data = b"0123456789abcdef5678\n"
        Path("a").write_bytes(data)
        for cmd in ["hexdump -C", "hd"]:
            with self.subTest(cmd=cmd):
                expected = self.invoke(cmd, data)
                self.assertIn(b"|5678.|", expected)
                self.assertEqual(self.invoke(cmd + " a missing", status=1,
                                             errors=[b"missing"]), expected)

    def test_read_errors(self):
        Path("a").write_bytes(b"hello\n")
        Path("z").write_bytes(b"world\n")
        Path("sub").mkdir()
        for cmd in ["od -An -tx1z", "hexdump -C", "strings"]:
            with self.subTest(cmd=cmd):
                expected = self.invoke(cmd + " a z")
                self.assertIn(b"world", expected)
                self.assertEqual(self.invoke(cmd + " a sub z missing", status=1,
                                            errors=[b"sub", b"missing"]), expected)

    def test_string_length(self):
        self.assertEqual(self.invoke("od -S 3", b"ab\0hello\0"), b"0000003 hello\n")

    def test_hex_pairs(self):
        self.assertEqual(self.invoke("xxd -r -p", b"0x61, 0x62"), b"ab")
        self.assertEqual(self.invoke("xxd -r", b"00000000: 61 6 2 63\n"), b"ac")

    def test_alternative(self):
        self.assertEqual(self.invoke("getopt -a -o vo: -l value:,output: -- -v -o f -value g"),
                         b" -v -o 'f' --value 'g' --\n")

    def test_argument_bytes(self):
        args = [b"-o", b"caf\xe9", b"--out=\xff", b"-o\xfe", b"\xfd"]
        self.assertEqual(self.invoke("getopt -o o: -l out: --", extra=args),
                         b" -o 'caf\xe9' --out '\xff' -o '\xfe' -- '\xfd'\n")

    def test_unaligned(self):
        for flag, encoding in zip("lbLB", ["utf-16le", "utf-16be", "utf-32le", "utf-32be"]):
            with self.subTest(flag=flag):
                data = b"\1" + "hello".encode(encoding)
                self.assertEqual(self.invoke("strings -t d -e " + flag, data), b"      1 hello\n")

    def test_lowercase(self):
        for flags in ["-d", "-di"]:
            self.assertEqual(self.invoke("basenc --base16 " + flags, b"6a6b"), b"jk")


if __name__ == "__main__":
    unittest.main()
