"""Staging into a root whose directories already exist leaves a consistent ext2 image.

debugfs's mkdir of an existing name reports "already exists" but leaves a new directory
inode and block written and unmarked in the bitmaps, so a later write in the same batch
can take that block. Staging must only create the directories that are missing.
"""

import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('rust_host_stage', ROOT / 'scripts/rust_host_stage.py')
STAGE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(STAGE)


class StageDirectoriesTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.mke2fs, self.debugfs, self.e2fsck = STAGE.require_e2fsprogs('mke2fs', 'debugfs', 'e2fsck')

    def debugfs_batch(self, image, commands):
        script = self.root / 'commands'
        script.write_text(commands)
        subprocess.run([self.debugfs, '-w', '-f', script, image], check=True, capture_output=True)

    def assert_clean(self, image):
        check = subprocess.run([self.e2fsck, '-f', '-n', image], capture_output=True, text=True)
        self.assertEqual(check.returncode, 0, check.stdout + check.stderr)

    def elf(self, name, size):
        path = self.root / name
        path.write_bytes(b'\x7fELF' + bytes(range(256)) * (size // 256))
        return path

    def test_existing_parents_are_not_recreated(self):
        image = self.root / 'root.img'
        subprocess.run([self.mke2fs, '-q', '-t', 'ext2', '-b', '1024', '-F', image, '16M'],
                       check=True, capture_output=True)
        # The seed root already has the staging parents, and here the first suite's directory
        # too, so 5 of 5 mkdirs in the first batch name existing directories. (When a later
        # mkdir in the batch succeeds it can reuse the leftover inode and block, depending on
        # where the allocator places it, which hides the defect.)
        self.debugfs_batch(image, 'mkdir /sbin\nmkdir /usr\nmkdir /usr/libexec\nmkdir /usr/libexec/breenix\n'
                                  'mkdir /usr/libexec/breenix/one\n')
        self.assert_clean(image)

        # Whether a following write reuses the leftover inode and block (and so hides it)
        # depends on block-group placement, so assert on the batch debugfs is given.
        batches = []
        real_run = subprocess.run

        def run(args, *rest, **options):
            if '-w' in args and '-f' in args:
                batches.append(Path(args[args.index('-f') + 1]).read_text())
            return real_run(args, *rest, **options)

        first = [('/sbin/suite-one', self.elf('one', 64 * 1024), '0755')]
        with patch.object(STAGE.subprocess, 'run', side_effect=run):
            STAGE.stage_files(image, ['/usr/libexec/breenix/one'], first)
        self.assertEqual([line for line in batches[-1].splitlines() if line.startswith('mkdir ')], [])
        self.assert_clean(image)

        # A second suite in the same boot stages into the same image; its resize checks first.
        second = [('/sbin/suite-two', self.elf('two', 64 * 1024), '0755'),
                  ('/usr/libexec/breenix/two/tool', self.elf('tool', 32 * 1024), '0755')]
        with patch.object(STAGE.subprocess, 'run', side_effect=run):
            STAGE.stage_files(image, ['/usr/libexec/breenix/two'], second)
        self.assertEqual([line for line in batches[-1].splitlines() if line.startswith('mkdir ')],
                         ['mkdir /usr/libexec/breenix/two'])
        self.assert_clean(image)

    def test_missing_directories_lists_only_absent_paths_in_order(self):
        image = self.root / 'root.img'
        subprocess.run([self.mke2fs, '-q', '-t', 'ext2', '-F', image, '4M'],
                       check=True, capture_output=True)
        self.debugfs_batch(image, 'mkdir /sbin\nmkdir /usr\n')
        self.assertEqual(
            STAGE.missing_directories(image, ['/sbin', '/usr', '/usr/libexec', '/usr/libexec/x', '/usr']),
            ['/usr/libexec', '/usr/libexec/x'])

    def test_missing_directories_refuses_a_file_in_the_way(self):
        image = self.root / 'root.img'
        subprocess.run([self.mke2fs, '-q', '-t', 'ext2', '-F', image, '4M'],
                       check=True, capture_output=True)
        self.debugfs_batch(image, f'write "{self.elf("file", 256)}" /usr\n')
        with self.assertRaisesRegex(ValueError, r'/usr.*not a directory'):
            STAGE.missing_directories(image, ['/usr', '/usr/libexec'])


if __name__ == '__main__':
    unittest.main()
