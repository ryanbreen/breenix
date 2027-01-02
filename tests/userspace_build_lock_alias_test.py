#!/usr/bin/env python3
"""userspace/programs/build.sh does not wait on a userspace build lock its caller holds.

scripts/build-lock.py exports the lock path as its caller spelled it. When build.sh is reached
through another spelling of the same checkout (a symlink, or another letter case on a
case-insensitive volume), its own path differs as a string from the inherited one, so a string
comparison took the lock again and waited on the caller that holds it. build.sh compares the
files' identity (`test -ef`), as scripts/build-toolchain.sh and toolchain/tests/host-check.py do.
"""
import fcntl
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
LOCK_ENV = 'BREENIX_USERSPACE_BUILD_LOCK'


class InheritedLockThroughAlias(unittest.TestCase):
    def test_build_sh_reached_through_a_symlinked_checkout_does_not_wait_on_its_caller(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        repo = Path(temp.name) / 'repo'
        (repo / 'scripts').mkdir(parents=True)
        (repo / 'userspace/programs').mkdir(parents=True)
        # The commands, Gus Kit, and BreenGL are there, so build.sh fetches none of them.
        for manifest in ('userland/Cargo.toml', 'guskit/app/Cargo.toml', 'breengel/Cargo.toml'):
            (repo / manifest).parent.mkdir(parents=True)
            (repo / manifest).touch()
        shutil.copy2(ROOT / 'scripts/build-lock.py', repo / 'scripts')
        shutil.copy2(ROOT / 'userspace/programs/build.sh', repo / 'userspace/programs')
        lock = repo / 'target/userspace-build.lock'
        lock.parent.mkdir()
        alias = Path(temp.name) / 'alias'
        alias.symlink_to(repo, target_is_directory=True)
        # The caller holds the lock and exported it under the checkout's real spelling;
        # build.sh runs through the alias, whose `pwd` keeps the symlink's spelling.
        fd = os.open(lock, os.O_RDWR | os.O_CREAT, 0o600)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX)
        env = dict(os.environ, **{LOCK_ENV: str(lock)})
        try:
            done = subprocess.run(['bash', str(alias / 'userspace/programs/build.sh'), '--no-such-option'],
                                  env=env, capture_output=True, text=True, timeout=10)
        except subprocess.TimeoutExpired as expired:
            self.fail(f'build.sh waited on the lock its caller holds: {expired.stderr!r}')
        self.assertNotIn('build-lock: waiting', done.stderr)
        # Reached option parsing, which refuses the unknown option with its usage line.
        self.assertEqual(done.returncode, 2, done.stderr)
        self.assertIn('Usage:', done.stderr)


if __name__ == '__main__':
    unittest.main()
