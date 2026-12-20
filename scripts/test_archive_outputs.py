"""Run with python3 -m unittest scripts.test_archive_outputs after a host release build."""
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[1] / "userland"
BIN = ROOT / "target/release"


def members(path):
    with zipfile.ZipFile(path) as archive:
        return {name: archive.read(name) for name in archive.namelist()}


class Archives(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)

    def invoke(self, cmd, *args, data=b"", status=0):
        result = subprocess.run([BIN / cmd, *args], cwd=self.dir, input=data,
                                capture_output=True, umask=0o027, env={**os.environ, "PATH": str(BIN)})
        self.assertEqual(result.returncode, status, result.stderr)
        return result

    def fixture(self, cmd, case):
        suite = ROOT / cmd / "suite"
        cases = json.loads((suite / "manifest.json").read_bytes())["cases"]
        spec = next(c for c in cases if c["id"] == case)
        fixture = suite / "fixtures" / (spec["fixture"] + ".json")
        for entry in json.loads(fixture.read_bytes())["entries"]:
            path = self.dir / entry["path"]
            if entry["kind"] == "directory":
                path.mkdir(exist_ok=True)
            else:
                path.write_bytes(bytes.fromhex(entry["hex"]))
        stdin = suite / "inputs" / (case + ".in")
        return spec["argv"], stdin.read_bytes() if stdin.exists() else b""

    def test_zip_writes(self):
        for case in ("create", "store", "recurse", "delete", "update"):
            with self.subTest(case=case):
                args, data = self.fixture("zip", case)
                dest = self.dir / args[1]
                if case in ("delete", "update"):
                    expected = members(dest)
                    if case == "delete":
                        del expected["src/text"]
                    else:
                        expected["text"] = b"old"
                elif case == "recurse":
                    expected = {"sub/": b"", "sub/text": (self.dir / "sub/text").read_bytes()}
                else:
                    expected = {"text": (self.dir / args[2]).read_bytes()}
                self.invoke("zip", *args, data=data)
                self.assertEqual(members(dest), expected)
                if case == "store":
                    with zipfile.ZipFile(dest) as archive:
                        self.assertEqual(archive.getinfo("text").compress_type, zipfile.ZIP_STORED)
                dest.unlink()

    def test_notes(self):
        args, data = self.fixture("zipnote", "edit")
        dest = self.dir / "files.zip"
        original = members(dest)
        self.invoke("zipnote", *args, data=data)
        self.assertEqual(members(dest), {"renamed": original["src/text"]})
        with zipfile.ZipFile(dest) as archive:
            self.assertEqual(archive.comment, b"archive")
            self.assertEqual(archive.getinfo("renamed").comment, b"note")

    def test_parts(self):
        for case, count in (("split", 1), ("pieces", 3)):
            args, data = self.fixture("zipsplit", case)
            original = members(self.dir / "files.zip")
            self.invoke("zipsplit", *args, data=data)
            parts = list(self.dir.glob("files[0-9]*.zip"))
            self.assertEqual(len(parts), count)
            contents = []
            for part in parts:
                contents.extend(members(part).items())
                part.unlink()
            self.assertCountEqual(contents, original.items())

    def test_zstd_files(self):
        for case, dest in (("file", "a.zst"), ("remove", "text.zst")):
            args, data = self.fixture("zstd", case)
            src = self.dir / "text"
            original = src.read_bytes()
            self.invoke("zstd", *args, data=data)
            self.assertEqual(subprocess.check_output(["zstd", "-dc", self.dir / dest]), original)
            self.assertEqual(src.exists(), case == "file")
        args, data = self.fixture("unzstd", "file")
        self.invoke("unzstd", *args, data=data)
        self.assertEqual((self.dir / "out").read_bytes(), original)
        self.assertTrue((self.dir / "text.zst").exists())

    def test_permissions(self):
        self.invoke("zip", "-q", "new.zip", "-", data=b"x")
        self.invoke("zstd", "-q", "-o", "s.zst", data=b"x")
        for name in ("new.zip", "s.zst"):
            with self.subTest(name=name):
                self.assertEqual((self.dir / name).stat().st_mode & 0o777, 0o640)

    def test_odd_second(self):
        src = self.dir / "odd"
        src.write_bytes(b"x")
        os.utime(src, (1577880001, 1577880001))
        self.invoke("zip", "-q", "a.zip", "odd")
        with zipfile.ZipFile(self.dir / "a.zip") as archive:
            self.assertIn(b"UT\x05\x00\x01" + (1577880001).to_bytes(4, "little"),
                          archive.getinfo("odd").extra)
        for flag in ("-u", "-f"):
            self.invoke("zip", flag, "a.zip", "odd", status=12)

    def test_no_work(self):
        src = self.dir / "even"
        src.write_bytes(b"x")
        os.utime(src, (1577880000, 1577880000))
        self.invoke("zip", "-q", "a.zip", "even")
        dest = self.dir / "a.zip"
        before = dest.stat().st_ino
        self.invoke("zip", "-u", "a.zip", "even", status=12)
        self.assertEqual(dest.stat().st_ino, before)

    def test_default_split(self):
        with zipfile.ZipFile(self.dir / "big.zip", "w") as archive:
            for i in range(4):
                archive.writestr(str(i), b"x" * 20000)
        result = self.invoke("zipsplit", "-t", "big.zip")
        self.assertTrue(result.stdout.startswith(b"4 zip files"), result.stdout)

    def test_missing(self):
        (self.dir / "exists").write_bytes(b"x")
        result = self.invoke("zip", "m.zip", "exists", "missing")
        self.assertIn(b"name not matched: missing", result.stdout)
        self.assertEqual(members(self.dir / "m.zip"), {"exists": b"x"})

    def test_list_end(self):
        (self.dir / "ok").write_bytes(b"x")
        result = self.invoke("zip", "x.zip", "-x", "*.tmp", "-i", "ok", "-q", "ok")
        self.assertEqual(result.stdout, b"")
        self.assertEqual(members(self.dir / "x.zip"), {"ok": b"x"})

    def test_filter(self):
        result = self.invoke("zip", "-7", data=b"abc\n")
        self.assertEqual(members(io.BytesIO(result.stdout)), {"-": b"abc\n"})

    def test_plain(self):
        (self.dir / "plain").write_bytes(b"needle\nhay\n")
        self.assertEqual(self.invoke("zstdgrep", "needle", "plain").stdout, b"needle\n")
        self.assertEqual(self.invoke("zstdless", "plain").stdout, b"needle\nhay\n")
        (self.dir / "bad").write_bytes(b"\x28\xb5\x2f\xfd")
        self.assertTrue(self.invoke("zstdgrep", "needle", "bad", status=2).stderr)
