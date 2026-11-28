"""The userspace build script must find libc.a where the build put it.

userspace/programs/build.rs scans libc.a's symbol index and sets
`libc_has` for each C function the suites may call. A staged generation
keeps libc.a outside libs/libbreenix-libc/target, and an absent archive
used to compile every suite as if libc had no functions at all.
"""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BUILD_SCRIPT = ROOT / 'userspace/programs/build.rs'


def gnu_archive(*names):
    """A GNU ar archive holding only its symbol index (the `/` member)."""
    strings = b''.join(name.encode() + b'\0' for name in names)
    body = len(names).to_bytes(4, 'big') + b''.join((68).to_bytes(4, 'big') for _ in names) + strings
    if len(body) % 2:
        body += b'\n'
    header = b'/'.ljust(16) + b'0'.ljust(12) + b'0'.ljust(6) + b'0'.ljust(6) + b'0'.ljust(8)
    header += str(len(body)).encode().ljust(10) + b'`\n'
    return b'!<arch>\n' + header + body


class LibcProbe(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.work = Path(tempfile.mkdtemp(prefix='libc-probe-'))
        cls.script = cls.work / 'build-script'
        subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '-o', cls.script, BUILD_SCRIPT],
                       cwd=ROOT, check=True, capture_output=True)
        # The script validates the Rust library pin through the repository tool.
        cls.root = cls.work / 'repo'
        (cls.root / 'scripts').mkdir(parents=True)
        tool = cls.root / 'scripts/rust-fork.sh'
        tool.write_text('#!/bin/sh\nexit 0\n')
        tool.chmod(0o755)
        cls.manifest = cls.root / 'userspace/programs'
        cls.manifest.mkdir(parents=True)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.work)

    def run_script(self, **environment):
        env = {'PATH': os.environ['PATH'], 'CARGO_MANIFEST_DIR': str(self.manifest),
               'TARGET': 'x86_64-breenix', 'CARGO_CFG_TARGET_ARCH': 'x86_64', **environment}
        return subprocess.run([self.script], env=env, capture_output=True, text=True)

    def test_named_archive_is_scanned(self):
        archive = self.work / 'staged/sysroot/usr/lib/libc.a'
        archive.parent.mkdir(parents=True, exist_ok=True)
        archive.write_bytes(gnu_archive('__errno_location', 'pthread_create', 'unrelated'))
        result = self.run_script(BREENIX_LIBC_ARCHIVE=str(archive))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('cargo:rustc-cfg=libc_has="__errno_location"', result.stdout)
        self.assertIn('cargo:rustc-cfg=libc_has="pthread_create"', result.stdout)
        self.assertNotIn('libc_has="unrelated"', result.stdout)
        self.assertIn(f'cargo:rerun-if-changed={archive}', result.stdout)
        self.assertIn('cargo:rerun-if-env-changed=BREENIX_LIBC_ARCHIVE', result.stdout)

    def test_absent_archive_fails_the_build(self):
        result = self.run_script(BREENIX_LIBC_ARCHIVE=str(self.work / 'missing/libc.a'))
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('missing/libc.a', result.stderr)
        self.assertNotIn('libc_has=', result.stdout)


if __name__ == '__main__':
    unittest.main()
