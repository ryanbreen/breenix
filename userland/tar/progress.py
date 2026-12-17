"""Host checks for progress fields that vary with time or need a live signal."""
from pathlib import Path
import os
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

    def test_verify_totals(self):
        (self.root / "data").write_bytes(b"hello")
        result = subprocess.run([TAR, "-cWf", "a", "--totals", "--checkpoint=1", "data"],
                                cwd=self.root, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stderr.startswith(
            b"tar: Write checkpoint 1\ntar: Read checkpoint 2\n"
            b"Total bytes written: 10240 (10KiB, "), result.stderr)

    def test_list_skips_payload_records(self):
        # GNU tar 1.35 seeks over whole records between the two headers.
        (self.root / "big").write_bytes(bytes(300 * 1024))
        (self.root / "member").write_bytes(b"hello")
        subprocess.run([TAR, "cf", "a", "big", "member"], cwd=self.root, check=True)
        result = subprocess.run([TAR, "-tRf", "a", "--checkpoint=1", "--totals"],
                                cwd=self.root, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, b"block 0: big\nblock 601: member\n"
                         b"block 603: ** Block of NULs **\n")
        self.assertTrue(result.stderr.startswith(b"tar: Read checkpoint 1\ntar: Read checkpoint 2\n"
                        b"Total bytes read: 317440 ("), result.stderr)
        for source, dots in [("a", b""), ("-", b"......")]:
            data = (self.root / "a").read_bytes() if source == "-" else None
            result = subprocess.run([TAR, "-tf", source, "--checkpoint=.5"], input=data,
                                    cwd=self.root, capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, b"big\n" + dots + b"member\n")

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

    def test_preview_parent_components(self):
        (self.root / "f").write_bytes(b"data")
        os.link(self.root / "f", self.root / "h")
        (self.root / "last").touch()
        subprocess.run([TAR, "-cf", "a", "--transform=s,^f$,../f,;s,^h$,dir/h,;s,^last$,dir/last,",
                        "f", "h", "last"], cwd=self.root, check=True)
        result = subprocess.run([TAR, "-tf", "a", "--show-transformed-names", "--strip-components=1"],
                                cwd=self.root, capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, b"\nh\nlast\n")
        self.assertEqual(result.stderr, b"tar: Removing leading `../' from member names\n"
                         b"tar: Removing leading `../' from hard link targets\n")

    def test_long_header_blocks(self):
        name = "n" * 120
        (self.root / name).write_bytes(b"hello")
        (self.root / "link").symlink_to(name)
        subprocess.run([TAR, "-cf", "a", "--format=gnu", name, "link"], cwd=self.root, check=True)
        (self.root / "out").mkdir()
        for args, offset in [(["-tRf", "a"], 0), (["-xvRf", "a", "-C", "out"], 1)]:
            with self.subTest(args=args):
                result = subprocess.run([TAR, *args], cwd=self.root, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, (f"block {offset}: {name}\nblock {4 + offset}: link\n"
                                 "block 7: ** Block of NULs **\n").encode())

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
