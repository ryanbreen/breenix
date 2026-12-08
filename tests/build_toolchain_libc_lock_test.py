#!/usr/bin/env python3
"""build-toolchain.sh copies a supplied libc.a only under the per-checkout userspace build lock.

userspace/programs/build.sh holds target/userspace-build.lock while it republishes the
checkout's libc.a uncleaned and strips it again. scripts/boot-interactive.sh then hands that
archive to build-toolchain.sh, which installs it into the bundle and links the corpus against
the installed copy. The copy must wait for the lock, so a concurrent build.sh can never hand the
bundle an uncleaned archive; a caller that already holds the lock must not wait for itself.
"""
import fcntl
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import unittest

from e6_release_inventory_test import MARKER, gnu_archive

ROOT = Path(__file__).resolve().parents[1]
LOCK_ENV = 'BREENIX_USERSPACE_BUILD_LOCK'


class SuppliedLibcLock(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.temp = Path(temp.name)
        self.repo = self.temp / 'repo'
        (self.repo / 'scripts').mkdir(parents=True)
        for name in ('build-toolchain.sh', 'build-lock.py', 'userspace_generation.py'):
            shutil.copy2(ROOT / 'scripts' / name, self.repo / 'scripts')
        subprocess.run(['git', 'init', '-q', str(self.repo)], check=True)
        subprocess.run(['git', '-C', str(self.repo), '-c', 'user.name=t', '-c', 'user.email=t@t',
                        'commit', '-q', '--allow-empty', '-m', 't'], check=True)
        self.lock = self.repo / 'target/userspace-build.lock'
        self.lock.parent.mkdir()
        self.archive = self.temp / 'libc.a'
        self.archive.write_bytes(gnu_archive(MARKER, 'uncleaned'))
        # An `install` shim records what each copy of the archive read, then copies it.
        shims = self.temp / 'bin'
        shims.mkdir()
        self.copies = self.temp / 'copies'
        install = shims / 'install'
        install.write_text('#!/bin/sh\n'
                           f'case "$3" in "{self.archive}") cat "$3" >> "{self.copies}" ;; esac\n'
                           'exec /usr/bin/install "$@"\n')
        install.chmod(0o755)
        self.env = {**os.environ, 'PATH': f'{shims}:{os.environ["PATH"]}',
                    'BREENIX_TOOLCHAIN_CLANG': '/nonexistent/clang', 'BREENIX_TOOLCHAIN_LLD': '/nonexistent/lld',
                    'BREENIX_TOOLCHAIN_CLANG_SHA256': '0' * 64, 'BREENIX_TOOLCHAIN_LLD_SHA256': '0' * 64}
        self.env.pop(LOCK_ENV, None)

    def start(self, env):
        return subprocess.Popen([str(self.repo / 'scripts/build-toolchain.sh'), '--arch', 'aarch64',
                                 '--output', str(self.temp / 'bundle'), '--libc', str(self.archive)],
                                env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
                                start_new_session=True)

    def hold_lock(self):
        fd = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o600)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX)
        return fd

    def test_the_copy_waits_for_a_build_holding_the_lock(self):
        fd = self.hold_lock()
        # The holder is mid-republish: the archive is not yet a whole E6 libc,
        # and only the copy taken after the holder lets go is checked.
        self.archive.write_bytes(b'!<arch>\n')
        run = self.start(self.env)
        self.assertIn('build-lock: waiting', run.stderr.readline())
        # The holder cleans the archive in place before it lets go.
        self.archive.write_bytes(gnu_archive(MARKER, 'cleaned'))
        fcntl.flock(fd, fcntl.LOCK_UN)
        _, err = run.communicate(timeout=60)
        # The run fails later (this repository has no linker script); only the copy matters.
        self.assertNotEqual(run.returncode, 0)
        self.assertNotIn('not an E6 libc archive', err)
        self.assertEqual(self.copies.read_bytes(), gnu_archive(MARKER, 'cleaned'))
        self.assertFalse((self.temp / 'bundle').exists())

    def test_a_caller_holding_the_lock_does_not_wait_for_itself(self):
        self.hold_lock()
        run = self.start({**self.env, LOCK_ENV: str(self.lock)})
        _, err = run.communicate(timeout=60)
        self.assertNotIn('build-lock: waiting', err)
        self.assertEqual(self.copies.read_bytes(), gnu_archive(MARKER, 'uncleaned'))

    def test_a_lock_inherited_through_a_symlinked_checkout_is_not_taken_again(self):
        # build-lock.py exports the lock path as its caller spelled it, here through a
        # symlink to the checkout; build-toolchain.sh spells its own from its script path.
        alias = self.temp / 'alias'
        alias.symlink_to(self.repo)
        self.hold_lock()
        run = self.start({**self.env, LOCK_ENV: str(alias / 'target/userspace-build.lock')})
        try:
            _, err = run.communicate(timeout=60)
        except subprocess.TimeoutExpired:
            # build-lock.py, waiting in flock, holds the stderr pipe too.
            os.killpg(run.pid, signal.SIGKILL)
            run.communicate()
            self.fail('build-toolchain.sh waited on the lock its caller holds')
        self.assertNotIn('build-lock: waiting', err)
        self.assertEqual(self.copies.read_bytes(), gnu_archive(MARKER, 'uncleaned'))

    def finish_without_waiting(self, run):
        try:
            _, err = run.communicate(timeout=60)
        except subprocess.TimeoutExpired:
            os.killpg(run.pid, signal.SIGKILL)
            run.communicate()
            self.fail('build-toolchain.sh waited on the lock its caller holds')
        self.assertNotIn('build-lock: waiting', err)
        self.assertEqual(self.copies.read_bytes(), gnu_archive(MARKER, 'uncleaned'))

    def test_a_lock_inherited_through_another_letter_case_is_not_taken_again(self):
        # On a case-insensitive volume REPO and repo name one directory, and
        # realpath keeps the spelling it was given.
        alias = self.temp / 'REPO'
        if not alias.exists() or not os.path.samefile(alias, self.repo):
            self.skipTest('the temporary directory is on a case-sensitive volume')
        self.hold_lock()
        self.finish_without_waiting(self.start({**self.env, LOCK_ENV: str(alias / 'target/userspace-build.lock')}))

    def test_a_relative_lock_path_survives_a_change_of_directory(self):
        # The wrapper takes the lock by a relative path, and its child changes
        # directory before it runs the bundle script.
        command = [str(self.repo / 'scripts/build-toolchain.sh'), '--arch', 'aarch64',
                   '--output', str(self.temp / 'bundle'), '--libc', str(self.archive)]
        run = subprocess.Popen(['python3', str(self.repo / 'scripts/build-lock.py'), 'target/userspace-build.lock',
                                LOCK_ENV, 'sh', '-c', 'cd / && exec "$0" "$@"', *command],
                               cwd=self.repo, env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                               text=True, start_new_session=True)
        self.finish_without_waiting(run)


if __name__ == '__main__':
    unittest.main()
