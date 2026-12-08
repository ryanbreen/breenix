#!/usr/bin/env python3
"""toolchain/tests/host-check.py does not wait on a userspace build lock its caller holds.

scripts/build-lock.py exports the lock path as its caller spelled it. On a case-insensitive
volume, REPO/target/userspace-build.lock and repo/target/userspace-build.lock name one file
while realpath keeps both spellings, so a string comparison took the lock again and waited
on the caller. host-check.py compares the files' identity, as scripts/build-toolchain.sh does.
"""
import fcntl
import importlib.util
import os
from pathlib import Path
import tempfile
import threading
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
LOCK_ENV = 'BREENIX_USERSPACE_BUILD_LOCK'


def load_host_check():
    spec = importlib.util.spec_from_file_location('toolchain_host_check', ROOT / 'toolchain/tests/host-check.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class InheritedLock(unittest.TestCase):
    def test_a_lock_inherited_through_another_letter_case_is_not_taken_again(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        repo = Path(temp.name) / 'repo'
        lock = repo / 'target/userspace-build.lock'
        lock.parent.mkdir(parents=True)
        alias = Path(temp.name) / 'REPO'
        if not alias.exists() or not os.path.samefile(alias, repo):
            self.skipTest('the temporary directory is on a case-sensitive volume')
        # The caller holds the lock (flock conflicts between open file descriptions,
        # also within one process) and names it through the other spelling.
        fd = os.open(lock, os.O_RDWR | os.O_CREAT, 0o600)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX)
        host_check = load_host_check()
        entered = threading.Event()

        def run():
            with host_check.userspace_build_lock():
                entered.set()

        alias_lock = str(alias / 'target/userspace-build.lock')
        with mock.patch.object(host_check, 'USERSPACE_BUILD_LOCK', lock), \
                mock.patch.dict(os.environ, {LOCK_ENV: alias_lock}):
            worker = threading.Thread(target=run, daemon=True)
            worker.start()
            waited = not entered.wait(timeout=10)
            # Let a waiting worker finish before the patches are undone.
            fcntl.flock(fd, fcntl.LOCK_UN)
            worker.join(timeout=10)
        self.assertFalse(waited, 'host-check.py waited on the lock its caller holds')


if __name__ == '__main__':
    unittest.main()
