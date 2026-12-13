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


CONFIG_OFFSET = 0x100
CONFIG = b"bootloader-config"


def elf_with_config(config=CONFIG, pad=0, shnum_extra=0, config_flags=2, null_decoy=False):
    """An ELF whose one PT_LOAD segment maps the ELF header and a .bootloader-config section.

    The section header table follows pad bytes of unloaded data, so pad moves e_shoff the way
    a longer .strtab does; shnum_extra appends empty section headers. null_decoy keeps CONFIG
    at the loaded offset under an SHT_NULL header also named .bootloader-config, and puts the
    live .bootloader-config header on an unloaded copy of config after it.
    """
    names = b"\0.bootloader-config\0.shstrtab\0"
    loaded = CONFIG if null_decoy else config
    shstrtab_offset = CONFIG_OFFSET + len(loaded)
    live_offset = shstrtab_offset + len(names) if null_decoy else CONFIG_OFFSET
    shoff = shstrtab_offset + len(names) + (len(config) if null_decoy else 0) + pad
    shoff += -shoff % 8
    shnum = 3 + int(null_decoy) + shnum_extra
    header = b"\x7fELF" + bytes([2, 1, 1]) + bytes(9)
    header += struct.pack("<HHIQQQIHHHHHH", 2, 62, 1, 0, 0x40, shoff, 0, 64, 56, 1, 64, shnum,
                          2 + int(null_decoy))
    phdr = struct.pack("<IIQQQQQQ", 1, 4, 0, 0, 0, shstrtab_offset, shstrtab_offset, 0x1000)
    image = header + phdr
    image += bytes(CONFIG_OFFSET - len(image)) + loaded + names
    image += config if null_decoy else b""
    image += bytes(shoff - len(image))
    image += bytes(64)
    if null_decoy:
        image += struct.pack("<IIQQQQIIQQ", 1, 0, config_flags, 0, CONFIG_OFFSET, len(CONFIG),
                             0, 0, 1, 0)
    image += struct.pack("<IIQQQQIIQQ", 1, 1, config_flags, 0, live_offset, len(config), 0, 0, 1, 0)
    image += struct.pack("<IIQQQQIIQQ", 20, 3, 0, 0, shstrtab_offset, len(names), 0, 0, 1, 0)
    image += bytes(64) * shnum_extra
    return image


class MaskSectionTableTests(unittest.TestCase):
    """DEV-380: masking e_shoff, e_shnum and e_shstrndx needs the same .bootloader-config."""

    def run_pair(self, reference, image):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "main.elf").write_bytes(reference)
            (root / "head.elf").write_bytes(image)
            return [subprocess.run(
                [sys.executable, str(SCRIPT), str(root / elf),
                 "--mask-section-table", str(root / other)],
                capture_output=True, text=True, check=False)
                for elf, other in (("main.elf", "head.elf"), ("head.elf", "main.elf"))]

    def test_moved_section_table_digests_match(self):
        main, head = self.run_pair(elf_with_config(), elf_with_config(pad=24))
        self.assertEqual(main.returncode, 0, main.stderr)
        self.assertEqual(head.returncode, 0, head.stderr)
        self.assertEqual(main.stdout, head.stdout)
        self.assertIn("section table masked", main.stdout)

    def test_planted_config_change_fails(self):
        planted = CONFIG.replace(b"config", b"CONFIG")
        for result in self.run_pair(elf_with_config(), elf_with_config(config=planted, pad=24)):
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn(".bootloader-config bytes differ", result.stderr)
            self.assertEqual(result.stdout, "")

    def test_config_flags_change_fails(self):
        result, _ = self.run_pair(elf_with_config(), elf_with_config(config_flags=3))
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(".bootloader-config sh_flags differ", result.stderr)

    def test_null_decoy_over_changed_config_fails(self):
        """A by-name lookup that skips SHT_NULL reads the live copy, which changed here."""
        planted = CONFIG.replace(b"config", b"CONFIG")
        for result in self.run_pair(elf_with_config(null_decoy=True),
                                    elf_with_config(config=planted, null_decoy=True, pad=24)):
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("2 sections named .bootloader-config", result.stderr)
            self.assertEqual(result.stdout, "")

    def test_section_count_change_fails(self):
        result, _ = self.run_pair(elf_with_config(), elf_with_config(shnum_extra=1))
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("e_shnum differs", result.stderr)


if __name__ == "__main__":
    unittest.main()
