"""Read back the command suite outputs with the debug binaries."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent
BIN = ROOT / "target/debug"


class OutputTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)

    def case(self, program, key):
        suite = ROOT / program / "suite"
        cases = json.loads((suite / "manifest.json").read_bytes())["cases"]
        args = next(c["argv"] for c in cases if c["id"] == key)
        return subprocess.run([BIN / program, *args], cwd=self.work,
                              input=(suite / "inputs" / f"{key}.in").read_bytes(),
                              capture_output=True, check=program != "localedef")

    def test_rules(self):
        self.case("zic", "rules")
        zone = self.work / "out/Test/City"
        self.assertTrue(zone.samefile(self.work / "out/Test/Alias"))
        (self.work / "TestCity").hardlink_to(zone)
        output = subprocess.check_output([BIN / "zdump", "-i", "-c", "2024,2025", "TestCity"],
                                         cwd=self.work, env=dict(os.environ, TZDIR="."))
        self.assertEqual(output, (ROOT / "zdump/suite/golden/compact.out").read_bytes())

    def test_fixed(self):
        self.case("zic", "fixed")
        zone = self.work / "out/Test/West"
        self.assertTrue(zone.samefile(self.work / "out/posixrules"))
        output = subprocess.check_output([BIN / "zdump", "-i", "-c", "2024,2025", zone])
        self.assertIn(b"\n-\t-\t-0530\tTWT\n", output)

    def test_numeric(self):
        fixture = ROOT / "localedef/suite/fixtures/numeric.json"
        for entry in json.loads(fixture.read_bytes())["entries"]:
            (self.work / entry["path"]).write_text(entry["text"])
        self.assertEqual(self.case("localedef", "numeric").returncode, 1)
        output = subprocess.check_output([BIN / "locale", "decimal_point", "thousands_sep"],
                                         env=dict(os.environ, LOCPATH=str(self.work), LC_ALL="out"))
        self.assertEqual(output, b",\n.\n")

    def test_attributes(self):
        (self.work / "f").touch()
        self.case("setfattr", "set")
        self.assertEqual(self.case("getfattr", "value").stdout, b"\x00\xff")
        self.assertEqual(self.case("getfattr", "empty").stdout,
                         b"# file: f\nuser.test=0x00ff\n\n")
        self.case("setfattr", "restore")
        self.assertEqual(subprocess.check_output(
            [BIN / "getfattr", "--only-values", "-n", "user.note", "f"], cwd=self.work), b"a\nb")
        self.case("attr", "set")
        self.assertEqual(self.case("attr", "get").stdout, b"val")
        self.assertIn(b'Attribute "x" has a 3 byte value for f\n', self.case("attr", "list").stdout)


if __name__ == "__main__":
    unittest.main()
