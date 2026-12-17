"""Run with the path to the workspace unzip. Build independent APPNOTE records."""
import json
import os
from pathlib import Path
from struct import pack
import subprocess
import sys
import tempfile
import unittest

BIN = Path(sys.argv.pop(1)).resolve()
SUITE = Path(__file__).resolve().parents[2] / 'unzip/suite'


def crc(data):
    # RFC 1952 section 8, reflected IEEE CRC-32.
    value = 0xffffffff
    for byte in data:
        value ^= byte
        for _ in range(8):
            value = (value >> 1) ^ (0xedb88320 if value & 1 else 0)
    return value ^ 0xffffffff


def archive(*members, wide=False, duplicate=False):
    # APPNOTE 4.3.7–16, 4.4, and 4.5.3. Fixed DOS date 2000-01-01.
    body = central = b''
    for name, data, mode in members:
        extra = pack('<HHQQ', 1, 16, len(data), len(data)) if wide else b''
        size = 0xffffffff if wide else len(data)
        fields = pack('<5H3I2H', 45 if wide else 20, 0, 0, 0, 0x2821,
                      crc(data), size, size, len(name), len(extra))
        central += b'PK\1\2\x1e\3' + fields + pack('<3H2I', 0, 0, 0, mode << 16,
                                                   len(body)) + name + extra
        body += b'PK\3\4' + fields + name + extra + data
    if duplicate:
        central *= 2
    count = len(members) + int(duplicate)
    end = b''
    if wide:
        end = b'PK\6\6' + pack('<Q2H2I4Q', 44, 45, 45, 0, 0, count, count, len(central), len(body))
        end += b'PK\6\7' + pack('<IQI', 0, len(body) + len(central), 1)
        count = 0xffff
    return body + central + end + b'PK\5\6' + pack(
        '<4H2IH', 0, 0, count, count, 0xffffffff if wide else len(central),
        0xffffffff if wide else len(body), 0)


def example(name):
    entry = json.loads((SUITE / f'fixtures/{name}.json').read_text())['entries'][0]
    return bytes.fromhex(entry['hex'])


class Zip(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / 'out'
        self.root.mkdir()
        self.guard = self.root.parent / 'guard'
        self.guard.write_bytes(b'keep')

    def run_zip(self, data, *args, after=(), status=2, reason=None):
        name = b'input.zip'
        (self.root / os.fsdecode(name)).write_bytes(data)
        p = subprocess.run([BIN, *args, name, *after], cwd=self.root, input=b'',
                           capture_output=True, timeout=5)
        self.assertEqual(self.guard.read_bytes(), b'keep')
        self.assertEqual(p.returncode, status, (args, p.stderr))
        if reason:
            self.assertIn(reason, p.stderr)
        return p.stdout

    def test_exclusion_is_not_a_selection(self):
        keep = self.root / 'keep.txt'
        keep.write_bytes(b'local edits')
        data = archive((b'keep.txt', b'archived', 0o100644),
                       (b'-x', b'literal', 0o100644))
        self.run_zip(data, '-o', after=('-x', 'keep.txt'), reason=b'unknown option')
        self.assertEqual(keep.read_bytes(), b'local edits')
        self.assertFalse((self.root / '-x').exists())
        self.run_zip(data, after=('-d', 'out', '--', '-x'), status=0)
        self.assertEqual((self.root / 'out/-x').read_bytes(), b'literal')
        self.assertFalse((self.root / 'out/keep.txt').exists())

    def test_zip64_and_bytes(self):
        data = archive((b'd/a\xff', b'\0\xff', 0o106755), wide=True)
        self.assertEqual(self.run_zip(data, '-p', status=0), b'\0\xff')
        self.assertIn(b'd/a\xff', self.run_zip(data, '-l', status=0))
        # APFS rejects non-UTF-8 paths. The native tree case runs on Breenix.
        data = archive((b'd/a', b'\0\xff', 0o106755), wide=True)
        self.run_zip(data, '-q', status=0)
        leaf = self.root / 'd/a'
        self.assertEqual(leaf.read_bytes(), b'\0\xff')
        self.assertEqual(leaf.stat().st_mode & 0o7777, 0o755)
        self.run_zip(data[:-98] + data[-97:], '-l')

    def test_paths_and_links(self):
        (self.root / 'outside').symlink_to('..')
        for name in [b'../guard', os.fsencode(self.guard), b'outside/guard',
                     b'd/../../guard', b'bad\0name']:
            self.run_zip(archive((name, b'bad', 0o100600)), '-qo')
        self.run_zip(archive((b'via', b'..', 0o120777),
                             (b'via/guard', b'bad', 0o100600)), '-qo')
        self.run_zip(archive((b'normal', b'text', 0o100644),
                             (b'link', b'normal', 0o120777)), '-q', status=0)
        self.assertEqual(os.readlink(self.root / 'link'), 'normal')

    def test_replace_is_atomic(self):
        file = self.root / 'file'
        os.link(self.guard, file)
        good = archive((b'file', b'new', 0o100644))
        self.run_zip(good, '-q')
        bad = good.replace(b'new', b'old')
        self.run_zip(bad, '-qo', reason=b'CRC')
        self.assertTrue(file.samefile(self.guard))
        self.assertEqual(len(list(self.root.iterdir())), 2)
        self.run_zip(good, '-qo', status=0)
        self.assertEqual(file.read_bytes(), b'new')
        file.unlink()
        file.symlink_to('../guard')
        self.run_zip(good, '-qo', status=0)
        self.assertFalse(file.is_symlink())

    def test_overlap_and_disagreement(self):
        file = (b'entry', b'text', 0o100644)
        self.run_zip(archive(file, duplicate=True), '-qo', reason=b'overlap')
        data = archive(file)
        self.run_zip(data.replace(b'entry', b'other', 1), '-qo')
        self.assertFalse((self.root / 'entry').exists())

    def test_descriptors_and_bounds(self):
        data = example('zip64')
        pos = data.index(b'PK\7\10')
        # Omit the optional signature and adjust the EOCD directory offset.
        unsigned = data[:pos] + data[pos+4:-6] + pack('<I', data.index(b'PK\1\2') - 4) + b'\0\0'
        self.assertEqual(self.run_zip(unsigned, '-p', status=0), b'Breenix\0\xff\n' * 64)
        self.run_zip(data[:pos+4] + bytes(4) + data[pos+8:], '-p', reason=b'descriptor')
        for declared in (1, 641):
            altered = bytearray(data)
            altered[pos+16:pos+24] = pack('<Q', declared)
            start = data.index(b'PK\1\2') + 24
            altered[start:start+4] = pack('<I', declared)
            self.run_zip(altered, '-qo', reason=b'size')
        self.assertFalse((self.root / '-').exists())
        wide = archive((b'a', b'x', 0o100600), wide=True)
        self.run_zip(wide.replace(pack('<QQ', 1, 1), pack('<QQ', 1 << 62, 1 << 62)), '-p')


if __name__ == '__main__':
    unittest.main()
