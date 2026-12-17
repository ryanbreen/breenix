"""Run with the directory containing the two workspace binaries."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

BIN = Path(sys.argv.pop(1)).resolve()
ROOT = Path(__file__).resolve().parents[2]
HEADER = (ROOT / 'tar/suite/inputs/unpack-gnu.in').read_bytes()[:512]


def record(name, data=b'', kind=b'0', link=b'', mode=0o644, size=None):
    # POSIX pax, ustar interchange. Override fields independently of the encoder.
    h = bytearray(HEADER)
    h[:100] = name.ljust(100, b'\0')
    h[100:108] = b'%07o\0' % mode
    h[124:136] = b'%011o\0' % (len(data) if size is None else size)
    h[156:157] = kind
    h[157:257] = link.ljust(100, b'\0')
    h[148:156] = b' ' * 8
    h[148:156] = b'%06o\0 ' % sum(h)
    return bytes(h) + data + bytes(-len(data) % 512)


class Archive(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name) / 'root'
        self.root.mkdir()
        self.guard = self.root.parent / 'outside'
        self.guard.write_bytes(b'kept')

    def invoke(self, *args, data=b'', status=0):
        p = subprocess.run([BIN / args[0], *args[1:]], cwd=self.root, input=data,
                           capture_output=True, timeout=5)
        self.assertEqual(p.returncode, status, (args, p.stderr))
        self.assertEqual(self.guard.read_bytes(), b'kept')
        return p.stdout

    def extract(self, data, status=2):
        self.invoke('tar', '-xpf', '-', data=data + bytes(1024), status=status)

    def test_links_and_parents(self):
        (self.root / 'existing').symlink_to('..')
        for body in [record(b'../outside', b'x'), record(b'existing/outside', b'x'),
                     record(b'alias', kind=b'1', link=b'../outside'),
                     record(b'late', kind=b'2', link=b'..') + record(b'late/outside', b'x'),
                     record(b'p', b'19 path=../outside\n', b'x') + record(b'benign', b'x')]:
            self.extract(body)
        self.assertFalse((self.root / 'alias').exists())

    def test_mode_directory_time_and_links(self):
        os.link(self.guard, self.root / 'victim')
        self.extract(record(b'/victim', b'y', mode=0o4755) +
                     record(b'd/', kind=b'5', mode=0o551) +
                     record(b'd/alias', kind=b'1', link=b'victim') +
                     record(b's', kind=b'2', link=b'victim'), 0)
        self.assertTrue((self.root / 'victim').samefile(self.root / 'd/alias'))
        self.assertEqual((self.root / 's').read_bytes(), b'y')
        self.assertEqual((self.root / 'd').stat().st_mtime, 946684800)
        (self.root / 'd').chmod(0o700)
        if os.geteuid():
            self.assertEqual((self.root / 'victim').stat().st_mode & 0o7777, 0o755)

    def test_bad_checksum_between_members(self):
        damaged = bytearray(record(b'b', b'data'))
        damaged[148:154] = b'000000'
        self.extract(record(b'a', b'first') + record(b'ext', b'14 path=stale\n', b'x') +
                     damaged + record(b'c', b'last'))
        self.assertEqual(sorted(p.name for p in self.root.iterdir()), ['a', 'c'])
        self.assertEqual((self.root / 'c').read_bytes(), b'last')

    def test_deep_exclusion(self):
        name = b'a/' * 2000 + b'x000'
        archive = (record(b'././@LongLink', name + b'\0', kind=b'L') +
                   record(name[:100]) + record(b'src/lib/sub/file') + bytes(1024))
        out = self.invoke('tar', '-tf', '-', '--exclude=*b', data=archive)
        self.assertEqual(out, name + b'\n')

    def test_bounded_headers(self):
        for body in [record(b'ext', kind=b'x', size=2**32),
                     record(b'ext', b'0 path=x\n', b'x'),
                     record(b'ext', b'999999999999999999999999 path=z\n', b'g'),
                     record(b'file', size=2**32)]:
            self.extract(body)

    def test_sparse_long_links_and_fifo(self):
        src = self.root / 'src'
        src.mkdir()
        name = 'n' * 130
        (src / name).write_bytes((bytes(8192) + b'a' * 512) * 25 + bytes(8192))
        os.link(src / name, src / 'other')
        (src / 'sym').symlink_to(name)
        os.mkfifo(src / 'pipe')
        for fmt in ['gnu', 'pax']:
            dest = self.root / fmt
            dest.mkdir()
            out = self.invoke('tar', '-cSf', '-', '--hole-detection=raw',
                              '--format=' + fmt, '-C', 'src', name, 'other', 'sym', 'pipe')
            self.assertLess(len(out), 65536)
            self.invoke('tar', 'xf', '-', '-C', fmt, data=out)
            self.assertTrue((dest / name).samefile(dest / 'other'))
            self.assertEqual((dest / 'sym').read_bytes(), (src / name).read_bytes())
            self.assertTrue((dest / 'pipe').is_fifo())

    def test_create_skips_rejected_names(self):
        (self.root / 'a').write_bytes(b'first')
        (self.root / 'z').write_bytes(b'last')
        long_name = 'n' * 130
        os.link(self.root / 'z', self.root / long_name)
        for fmt, rejected in [('gnu', 'missing'), ('ustar', long_name), ('v7', long_name)]:
            with self.subTest(fmt=fmt):
                data = self.invoke('tar', '-cf', '-', '--format=' + fmt,
                                   'a', rejected, 'z', status=2)
                self.assertEqual(len(data) % 10240, 0)
                self.assertEqual(self.invoke('tar', '-tf', '-', data=data), b'a\nz\n')
                self.assertEqual(data[1536:1540], b'last')
        data = self.invoke('cpio', '-oHnewc', data=b'a\nmissing\nz\n', status=2)
        self.assertEqual(len(data) % 512, 0)
        self.assertEqual(self.invoke('cpio', '-it', data=data), b'a\nz\n')

    def test_reference_sparse_formats(self):
        # GNU tar manual, Storing Sparse Files. A dense archive of the
        # same bytes would pass a round trip without testing a sparse map.
        fixtures = Path(__file__).resolve().parent / 'fixtures'
        for version, marker in [('gnu', None), ('0-0', b'GNU.sparse.offset='),
                                ('0-1', b'GNU.sparse.map='), ('1-0', b'GNU.sparse.major=1')]:
            with self.subTest(version=version):
                archive = (fixtures / f'sparse-{version}.in').read_bytes()
                if marker is None:
                    self.assertEqual(archive[156:157], b'S')
                else:
                    self.assertIn(marker, archive[512:1024])
                dest = self.root / version
                dest.mkdir()
                self.invoke('tar', '-xf', '-', '-C', dest, data=archive)
                self.assertEqual((dest / 'zeros').read_bytes(), (b'x' + bytes(262143)) * 5)

    def test_continue_after_bad_member(self):
        self.extract(record(b'd/', kind=b'5') + record(b'../outside', b'bad') +
                     record(b'd/ok', b'good') + record(b'link', kind=b'2', link=b'd/ok'))
        self.assertEqual((self.root / 'd').stat().st_mtime, 946684800)
        self.assertEqual((self.root / 'd').stat().st_mode & 0o777, 0o644)
        # After verifying restoration, allow the test to traverse the directory.
        (self.root / 'd').chmod(0o700)
        self.assertEqual((self.root / 'link').read_bytes(), b'good')

    def test_truncated_after_symlink(self):
        data = (record(b'd/', kind=b'5', mode=0o700) + record(b'd/f', b'kept') +
                record(b'd/s', kind=b'2', link=b'f') + record(b'z', size=200000))
        self.invoke('tar', '-xf', '-', data=data, status=2)
        self.assertEqual((self.root / 'd').stat().st_mode & 0o777, 0o700)
        self.assertEqual((self.root / 'd').stat().st_mtime, 946684800)
        self.assertEqual(os.readlink(self.root / 'd/s'), 'f')
        self.assertEqual((self.root / 'd/s').read_bytes(), b'kept')

    def test_special_metadata(self):
        pipe = self.root / 'fifo'
        pipe.touch()
        self.extract(record(b'fifo', kind=b'6', mode=0o666), 0)
        self.assertTrue(pipe.is_fifo())
        self.assertEqual(pipe.stat().st_mode & 0o777, 0o666)
        self.assertEqual(pipe.stat().st_mtime, 946684800)

    def test_select_early_alias(self):
        (self.root / 'a').write_bytes(b'hello')
        os.link(self.root / 'a', self.root / 'b')
        archive = self.invoke('cpio', '-oHnewc', data=b'a\nb\n')
        dest = self.root / 'selection'
        dest.mkdir()
        self.invoke('cpio', '-i', '-D', dest, 'a', data=archive)
        self.assertEqual((dest / 'a').read_bytes(), b'hello')
        self.assertFalse((dest / 'b').exists())

    def test_empty_subset_and_default_binary(self):
        (self.root / 'empty').touch()
        os.link(self.root / 'empty', self.root / 'unlisted')
        for args in [('-H', 'newc'), ()]:
            archive = self.invoke('cpio', '-o', *args, data=b'empty\n')
            dest = self.root / ('portable' if args else 'binary')
            dest.mkdir()
            self.invoke('cpio', '-i', '-D', dest, data=archive)
            self.assertEqual((dest / 'empty').read_bytes(), b'')

    def test_cpio_copy_in_owner(self):
        item = self.root / 'file'
        item.touch()
        archive = self.invoke('cpio', '-oHnewc', '-R', '12:34', data=b'file\n')
        item.unlink()
        if os.geteuid():
            self.invoke('cpio', '-iR', '1234:5678', data=archive, status=2)
        else:
            for owner, gid in [('1234:5678', 5678), ('1234', 34)]:
                self.invoke('cpio', '-iR', owner, data=archive)
                self.assertEqual((item.stat().st_uid, item.stat().st_gid), (1234, gid))
                item.unlink()

    def test_cpio_bounds_links_and_crc(self):
        src = self.root / 'src'
        src.mkdir()
        (src / 'a').write_bytes(b'payload')
        os.link(src / 'a', src / 'b')
        out = self.invoke('cpio', '-oHcrc', data=b'src/a\nsrc/b\n')
        self.invoke('cpio', '-i', data=out.replace(b'payload', b'changed'), status=2)
        dest = self.root / 'dest'
        dest.mkdir()
        self.invoke('cpio', '-idm', '-D', 'dest', data=out)
        self.assertTrue((dest / 'src/a').samefile(dest / 'src/b'))
        self.assertEqual((dest / 'src/b').read_bytes(), b'payload')
        self.invoke('cpio', '-id', '--no-absolute-filenames',
                    data=out.replace(b'src/a', b'../xx'), status=2)
        self.assertFalse((self.root.parent / 'xx').exists())
        self.invoke('cpio', '-it', data=out[:94] + b'FFFFFFFF' + out[102:], status=2)


if __name__ == '__main__':
    unittest.main()
