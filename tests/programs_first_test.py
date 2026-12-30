#!/usr/bin/env python3
"""scripts/programs_first.py: a kernel does not go to a machine whose programs are too old for it."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'scripts'))
import devvm
import programs_first


class ProgramsFirst(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        patched = patch.object(programs_first, 'ROOT', self.root)
        patched.start()
        self.addCleanup(patched.stop)
        self.git('init', '-q')
        self.pin = self.root / 'toolchain/rust-host/e6/aarch64.json'
        self.pin.parent.mkdir(parents=True)
        self.pin.write_text(json.dumps({'files_sha256': {'lib/tools/libc.a': 'old'}}))
        self.old = self.commit('')
        self.pin.write_text(json.dumps({'files_sha256': {'lib/tools/libc.a': 'new'}}))
        self.programs = self.commit('# the libraries change\n')
        self.kernel = self.commit(f'[package.metadata]\nprograms = "{self.programs}"\n')

    def git(self, *words):
        identity = ['-c', 'user.name=t', '-c', 'user.email=t@example.com', '-c', 'commit.gpgsign=false']
        return subprocess.run(['git', '-C', self.root, *identity, *words], check=True, capture_output=True,
                              text=True).stdout.strip()

    def commit(self, more):
        manifest = self.root / 'kernel/Cargo.toml'
        manifest.parent.mkdir(exist_ok=True)
        manifest.write_text('[package]\nname = "kernel"\n' + more)
        self.git('add', '-A')
        self.git('commit', '-q', '-m', 'one')
        return self.git('rev-parse', 'HEAD')

    def said(self, record=None, image=None, stopped=False, root='/dev/disk0p2', syncs=()):
        text = 'proc /proc proc rw 0 0\n/dev/disk0p2 / breenfs rw 0 0\n'
        for name, value in ((programs_first.NEXT, {} if stopped else None),
                            (programs_first.RECORD, record and {'image': {'root': root, 'commit': self.old},
                                                                'commit': record, 'syncs': syncs}),
                            (programs_first.IMAGE, image and {'commit': image})):
            text += f'== {name}\n' + ('' if value is None else json.dumps(value) + '\n')
        return text.encode()

    def test_a_kernel_needs_the_programs_that_its_manifest_names(self):
        accepted = lambda said, **options: programs_first.require(lambda command: said, **options)
        for good in (self.said(record=self.programs, image=self.old), self.said(image=self.kernel),
                     self.said(record=self.old, image=self.kernel, root='/dev/disk0p9')):
            accepted(good)
        accepted(self.said(), disk=self.kernel)
        accepted(self.said(image=self.old), kernel=self.old)
        for bad, words in ((self.said(record=self.old), 'has those of ' + self.old),
                           (self.said(), 'does not name'), (b'', 'does not name'),
                           (self.said(record=self.kernel, stopped=True), 'stopped partway')):
            with self.assertRaisesRegex(ValueError, words) as refusal:
                accepted(bad)
            self.assertNotIn('\n', str(refusal.exception))
        with self.assertRaisesRegex(ValueError, 'git fetch'):
            accepted(self.said(image='f' * 40))

    def test_a_program_that_a_later_sync_of_a_few_brought_from_an_older_commit_goes_first_too(self):
        sync = lambda commit, *only: {'commit': commit, 'only': only}
        accepted = lambda *syncs: programs_first.require(
            lambda command: self.said(record=self.programs, image=self.old, syncs=syncs))
        accepted(sync(self.programs), sync(self.kernel, 'one', 'two'))
        accepted(sync(self.old, 'one', 'two'), sync(self.programs))
        accepted(sync(self.programs), sync(self.old, 'one'), sync(self.kernel, 'one'), sync(self.old, '/etc/one'))
        with self.assertRaisesRegex(ValueError, 'older ones to the machine: one, two; the programs go first'):
            accepted(sync(self.programs), sync(self.old, 'two', 'one', 'three'), sync(self.kernel, 'three'))

    def test_a_toolchain_that_links_an_older_c_library_goes_first_too(self):
        def with_library(digest):
            manifest = {'id': 'aarch64-01234567-89abcdef', 'files': {'lib/libc.a': {'sha256': digest}}}
            said = self.said(record=self.programs) + (f'== /opt/breenix/rust/{manifest["id"]}/MANIFEST.json\n'
                                                      f'{json.dumps(manifest, indent=2)}\n').encode()
            programs_first.require(lambda command: said)
        with_library('new')
        with self.assertRaisesRegex(ValueError, 'toolchain aarch64-01234567-89abcdef builds'):
            with_library('old')
        self.pin.write_text(json.dumps({'files_sha256': {'lib/tools/libc.a': 'newer'}}))
        self.commit(f'[package.metadata]\nprograms = "{self.programs}"\n# more\n')
        with_library('newer')
        with_library('new')

    def test_the_vm_says_which_programs_it_has_unless_its_kernel_does(self):
        vm = unittest.mock.Mock(run=self.root)
        vm.guest.return_value = subprocess.CompletedProcess([], 0, self.said(image=self.old))

        # What bdev sent to a VM that is stopped is on its disk.
        files = {}
        reader = patch.object(devvm, 'disk_reader', return_value=files.get)
        reader.start()
        self.addCleanup(reader.stop)

        def give(kernel, disk, runs):
            (self.root / 'source-commit').write_text(disk + '\n')
            vm.qemu.return_value = 1 if runs else None
            with patch.object(programs_first, 'commit_of', return_value=kernel), \
                    patch.object(Path, 'read_bytes', return_value=b''):
                devvm.programs_reach(vm)
        give(self.kernel, self.old, False)
        self.assertFalse(vm.guest.called)
        give(self.old, self.programs, True)
        give(self.old, self.programs, False)
        self.assertEqual(vm.guest.call_count, 1)
        with self.assertRaisesRegex(ValueError, 'the programs go first'):
            give(self.old, self.old, False)
        record = {'image': {'root': '/dev/disk0', 'commit': self.old}, 'commit': self.programs, 'syncs': []}
        files[programs_first.RECORD] = json.dumps(record)
        give(self.old, self.old, False)
        # The disk is new enough, and what bdev sent since is not.
        files[programs_first.RECORD] = json.dumps(record | {'image': {'commit': self.programs}, 'commit': self.old})
        with self.assertRaisesRegex(ValueError, 'the programs go first'):
            give(self.old, self.programs, False)
        files[programs_first.NEXT] = '{}'
        with self.assertRaisesRegex(ValueError, 'stopped partway'):
            give(self.old, self.programs, False)
        del files[programs_first.NEXT]
        files[programs_first.RECORD] = json.dumps(record)
        name = 'aarch64-01234567-89abcdef'
        files[programs_first.SELECTED] = name + '\n'
        files[f'/opt/breenix/rust/{name}/MANIFEST.json'] = json.dumps(
            {'id': name, 'files': {'lib/libc.a': {'sha256': 'old'}}})
        with self.assertRaisesRegex(ValueError, f'toolchain {name} builds'):
            give(self.old, self.old, False)
        with self.assertRaisesRegex(ValueError, 'the programs go first'):
            give(self.old, self.old, True)

    def test_a_kernel_names_its_commit_once(self):
        name = b'Breenix version 0.1 commit='
        self.assertEqual(programs_first.commit_of(b'\0' + name + b'abcdef1-dirty\n'), 'abcdef1-dirty')
        self.assertIsNone(programs_first.commit_of(name + b'abcdef1\0' + name + b'abcdef2'))


if __name__ == '__main__':
    unittest.main()
