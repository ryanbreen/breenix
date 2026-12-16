"""Host integration of the image builder, NAME catalog and reader."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parents[1]
MAN = HERE.parent / "target/debug/man"


class Image(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(os.environ, MANPATH=tmp.name, TERM="breenix", MANWIDTH="60")

    def read(self, *args):
        return subprocess.check_output([MAN, *args], env=self.env)

    def test_image(self):
        subprocess.run([sys.executable, HERE / "install.py", self.root], check=True)
        names = set("ed vi ex view less more stty man script scriptreplay resize chvt "
                    "fgconsole openvt deallocvt setconsole setlogcons loadkeys dumpkeys "
                    "kbd_mode showkey setkeycodes setfont fbset passwd".split())
        self.assertEqual({p.stem for p in self.root.glob("man*/*")}, names)
        for path in sorted(self.root.glob("man*/*")):
            name, section = path.name.split(".")
            result = self.read(section, name)
            self.assertIn(b"\nNAME\n       " + name.encode() + b" - ", result)
            self.assertTrue(result.isascii())
            self.assertTrue(all(len(line) <= 60 for line in result.splitlines()), path)
            description = path.read_bytes().split(b"\\- ", 1)[1].splitlines()[0]
            self.assertTrue(self.read("-f", name).endswith(b" - " + description + b"\n"))
        # Queries must work with the index alone.
        (self.root / "man5/passwd.5").unlink()
        self.assertIn(b"passwd (5)", self.read("-k", "^passwd$"))

    def test_native_bytes(self):
        # The guest's native fixture also covers malformed path components.
        root = os.fsencode(self.root)
        os.makedirs(root + b"/man1")
        self.env["MANPATH"] = root
        with open(root + b"/man1/test.1", "wb") as page:
            page.write(b".SH NAME\na\xff \\- \x80\n")
        with open(root + b"/whatis", "wb") as index:
            index.write(b"a\xff\t1\t\x80\n")
        self.assertEqual(self.read(b"test"), b"NAME\n       a\xff - \x80\n")
        self.assertIn(b"a\xff (1)", self.read("-k", b"^\x80$"))
        self.assertIn(b"\x80", self.read("-f", b"a\xff"))


if __name__ == "__main__":
    unittest.main()
