#!/usr/bin/env python3
"""scripts/disk-write-scratch.sh writes only the new image it was asked for."""
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SECTORS = 141312


class Scratch(unittest.TestCase):
    def setUp(self):
        holder = tempfile.TemporaryDirectory()
        self.addCleanup(holder.cleanup)
        self.tmp = Path(holder.name)
        # A stand-in for the build and for the mkfs it makes.
        for path, body in {'bin/cargo': 'exit 0\n',
                           'target/release/breenfs-mkfs': 'printf VOLUME > "$3"\n'}.items():
            tool = self.tmp / path
            tool.parent.mkdir(parents=True)
            tool.write_text('#!/bin/sh\n' + body)
            tool.chmod(0o755)
        self.out, self.scratch = self.tmp / 'out', self.tmp / 'scratch'
        self.out.mkdir()
        self.scratch.mkdir()

    def make(self, image):
        env = dict(os.environ, PATH=f"{self.tmp / 'bin'}:{os.environ['PATH']}",
                   CARGO_TARGET_DIR=str(self.tmp / 'target'), TMPDIR=str(self.scratch))
        return subprocess.run([ROOT / 'scripts/disk-write-scratch.sh', image], env=env,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True)

    def refused(self, path):
        result = self.make(path)
        self.assertEqual(result.returncode, 2, f'{path}: {result.stderr}')
        self.assertIn('already exists', result.stderr)

    def link(self, name, target):
        link = self.out / name
        link.symlink_to(target)
        return link

    def test_it_leaves_neighbouring_and_existing_files_alone(self):
        image, neighbour = self.out / 'foo.img', self.out / 'foo.img.volume'
        neighbour.write_text('mine')
        made = self.make(image)
        self.assertEqual(made.returncode, 0, made.stderr)
        self.assertEqual(neighbour.read_text(), 'mine')
        data = image.read_bytes()
        self.assertTrue(data.startswith(b'BREENIX DISK WRITE TEST SCRATCH\n'))
        self.assertEqual((data[8192 * 512:][:6], len(data)), (b'VOLUME', SECTORS * 512))
        self.assertEqual(list(self.scratch.iterdir()), [])
        self.refused(image)
        self.refused(self.link('to-file', image))
        self.assertEqual(image.read_bytes(), data)

    def test_it_refuses_a_dangling_symlink_and_a_character_device(self):
        absent = self.out / 'absent'
        self.refused(self.link('dangling', absent))
        self.assertFalse(absent.exists())
        for path in (Path('/dev/null'), self.link('to-null', '/dev/null')):
            with self.subTest(path=path.name):
                self.refused(path)

    def test_it_leaves_a_file_that_takes_the_name_while_it_works(self):
        # A directory swapped in during the build, then a file made during the mkfs.
        out, old, incoming = self.out, self.tmp / 'old', self.tmp / 'incoming'
        incoming.mkdir()
        (incoming / 'swap.img').write_text('PRECIOUS DATA\n')
        late = out / 'late.img'
        for tool, command, image in (
                ('bin/cargo', f'mv "{out}" "{old}" && mv "{incoming}" "{out}"', out / 'swap.img'),
                ('target/release/breenfs-mkfs', f'echo PRECIOUS DATA > "{late}"', late)):
            with self.subTest(during=tool):
                path = self.tmp / tool
                usual = path.read_text()
                path.write_text(f'{usual.replace("exit 0", ":")}{command}\n')
                result = self.make(image)
                path.write_text(usual)
                self.assertEqual(image.read_bytes()[:64], b'PRECIOUS DATA\n')
                self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(sorted(p.name for p in out.iterdir()), ['late.img', 'swap.img'])

    @unittest.skipUnless(sys.platform == 'darwin', 'the RAM disk comes from hdiutil')
    def test_it_refuses_a_block_device_and_leaves_its_data(self):
        # The only disk this test names is the RAM disk it makes here.
        device = subprocess.run(['/usr/bin/hdiutil', 'attach', '-nomount', f'ram://{SECTORS}'],
                                check=True, capture_output=True, text=True).stdout.strip()
        self.addCleanup(subprocess.run, ['/usr/bin/hdiutil', 'detach', device],
                        check=True, capture_output=True)
        self.assertRegex(device, r'\A/dev/disk[0-9]+\Z')
        self.assertTrue(Path(device).is_block_device())
        precious = b'PRECIOUS DATA'.ljust(512, b'.')

        def sectors(write=False):
            """The first sector and the one the volume would land on."""
            found = []
            with open(device, 'r+b' if write else 'rb', buffering=0) as disk:
                for offset in (0, 8192 * 512):
                    disk.seek(offset)
                    found.append(disk.write(precious) if write else disk.read(512))
            return found

        for path in (Path(device), self.link('to-disk', device)):
            with self.subTest(link=path.is_symlink()):
                self.assertEqual(sectors(write=True), [512, 512])
                result = self.make(path)
                self.assertEqual(sectors(), [precious, precious], 'the disk was overwritten')
                self.assertEqual(result.returncode, 2, result.stderr)


if __name__ == '__main__':
    unittest.main()
