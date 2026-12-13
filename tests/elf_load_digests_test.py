"""Behaviour of scripts/elf-load-digests.py's --mask-build-id on a synthetic ELF."""
import hashlib
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/elf-load-digests.py"
STAMP = b"0123456789abcd"
SEGMENT_OFFSET = 0x100


def elf_with_segment(body):
    """A 64-bit little-endian ELF with one PT_LOAD segment holding body, plus an unloaded tail."""
    header = b"\x7fELF" + bytes([2, 1, 1]) + bytes(9)
    header += struct.pack("<HHIQQQIHHHHHH", 2, 62, 1, 0, 0x40, 0, 0, 64, 56, 1, 0, 0, 0)
    phdr = struct.pack("<IIQQQQQQ", 1, 5, SEGMENT_OFFSET, 0x1000, 0x1000, len(body), len(body), 0x1000)
    image = header + phdr
    image += bytes(SEGMENT_OFFSET - len(image)) + body
    return image + b"unloaded " + STAMP


class MaskBuildIdTests(unittest.TestCase):
    def run_script(self, body):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            elf = root / "kernel.elf"
            elf.write_bytes(elf_with_segment(body))
            output = root / "build/kernel-1/output"
            output.parent.mkdir(parents=True)
            output.write_text(f"cargo:rustc-env=BREENIX_BUILD_ID={STAMP.decode()}\n")
            return subprocess.run(
                [sys.executable, str(SCRIPT), str(elf), "--mask-build-id", str(root / "build")],
                capture_output=True, text=True, check=False)

    def test_one_loaded_stamp_is_masked(self):
        body = b"code " + STAMP + b" data"
        result = self.run_script(body)
        self.assertEqual(result.returncode, 0, result.stderr)
        masked = hashlib.sha256(body.replace(STAMP, b"#" * len(STAMP))).hexdigest()
        self.assertIn(f"masked 1 sha256 {masked}", result.stdout)

    def test_two_loaded_stamps_fail(self):
        result = self.run_script(b"code " + STAMP + b" data " + STAMP)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("2 times", result.stderr)

    def test_no_loaded_stamp_fails(self):
        result = self.run_script(b"code data")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("0 times", result.stderr)


if __name__ == "__main__":
    unittest.main()
