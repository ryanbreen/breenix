"""Host checks for progress fields that vary with time or need a live signal."""
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import unittest

TAR = Path(sys.argv.pop(1)).resolve()


class Progress(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_records(self):
        # GNU tar manual, Blocking. Header, data, and two end blocks
        # occupy exactly ten default records. Compression is outside them.
        (self.root / "data").write_bytes(bytes(197 * 512))
        for args, verb, action in [
            (["czf", "a.gz", "data"], b"written", b"Write"),
            (["tf", "a.gz"], b"read", b"Read"),
        ]:
            result = subprocess.run([TAR, *args, "--totals", "--checkpoint"],
                                    cwd=self.root, capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertRegex(result.stderr, rb"^tar: " + action + rb" checkpoint 10\nTotal bytes "
                             + verb + rb": 102400 \(100KiB, [0-9]+(?:\.[0-9])?(?:[KMGTPE]i)?B/s\)\n\Z")

    def test_requested_total(self):
        # The first prompt confirms that tar has installed its handler.
        (self.root / "data").write_bytes(b"hello")
        with subprocess.Popen([TAR, "-cwf", "a", "--totals=SIGUSR1", "--totals", "data"],
                              cwd=self.root, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE) as child:
            prompt = "add ‘data’?".encode()
            self.assertEqual(child.stdout.read(len(prompt)), prompt)
            child.send_signal(signal.SIGUSR1)
            _, err = child.communicate(b"y\n", timeout=10)
            self.assertEqual(child.returncode, 0, err)
            self.assertEqual(len(err.splitlines()), 2, err)
            self.assertTrue(err.startswith(b"Total bytes written: 0 ("), err)
            self.assertIn(b"\nTotal bytes written: 10240 (10KiB, ", err)

    def test_byte_names(self):
        name = b"data-\xff"
        (self.root / "data").write_bytes(b"x")
        result = subprocess.run([TAR, "-cvf", "-", "--index-file=index", "--show-stored-names",
                                 b"--transform=s,data," + name + b",", "data"],
                                cwd=self.root, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.split(b"\0", 1)[0], name)
        self.assertEqual((self.root / "index").read_bytes(), name + b"\n")


if __name__ == "__main__":
    unittest.main()
