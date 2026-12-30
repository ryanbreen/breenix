#!/usr/bin/env python3
"""Exercise linker freshness and stale installation with retained Cargo outputs."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]


class IncrementalTests(unittest.TestCase):
    def test_linker_only_edit_reruns_real_build_script_with_retained_target(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            project = root / 'userspace/programs'
            (project / 'src').mkdir(parents=True)
            (root / 'scripts').mkdir()
            verify = root / 'scripts/rust-fork.sh'
            verify.write_text('#!/bin/sh\nexit 0\n')
            verify.chmod(0o755)
            (root / 'rust-fork.toml').write_text('')
            (project / 'Cargo.toml').write_text('[package]\nname="freshness-fixture"\nversion="0.1.0"\nedition="2021"\n')
            (project / 'src/main.rs').write_text('fn main() {}\n')
            shutil.copyfile(ROOT / 'userspace/programs/build.rs', project / 'build.rs')
            linker = project / 'linker.ld'
            linker.write_text('/* initial script */\n')
            (project / 'linker-hosted.ld').write_text('/* hosted script */\n')
            # Supply the separately built archive the real build script tracks.
            archive = root / 'libs/libbreenix-libc/target/aarch64-breenix/release/libc.a'
            host = subprocess.check_output(['rustc', '-vV'], text=True)
            arch = next(line.split(': ')[1].split('-')[0] for line in host.splitlines() if line.startswith('host:'))
            archive = Path(str(archive).replace('aarch64-breenix', arch + '-breenix'))
            archive.parent.mkdir(parents=True)
            archive.write_bytes(b'!<arch>\n')
            env = dict(os.environ, CARGO_BUILD_JOBS='4')
            for key in ('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR'):
                env.pop(key, None)
            def build():
                result = subprocess.run(['cargo', 'build', '--offline', '--message-format=json'], cwd=project, env=env,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                messages = [json.loads(line) for line in result.stdout.splitlines()]
                self.assertFalse(any(message['reason'] == 'compiler-message'
                                     and message['message']['level'] == 'warning' for message in messages))
                binaries = [message for message in messages if message['reason'] == 'compiler-artifact'
                            and message.get('executable')]
                self.assertEqual(len(binaries), 1)
                return binaries[0]['fresh']
            self.assertFalse(build())
            self.assertTrue(build())
            linker.write_text('/* changed linker input only */\n')
            # Cargo records the build start time. Even a slow compile must
            # finish before the isolated fixture's modified input timestamp.
            edited = time.time_ns() + 2_000_000_000
            os.utime(linker, ns=(edited, edited))
            self.assertFalse(build())

    def test_a_changed_libc_relinks_a_userland_command(self):
        # As build.sh and as the development toolchain's build (scripts/devbox/dev_base.py) call it.
        for flag, more in (('-L native=', {}), ('-Lnative=', {'BREENIX_LINK_INPUTS_ONLY': '1'})):
            with self.subTest(flag):
                self.relinks(flag, more)

    def relinks(self, flag, more):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp).resolve()
            (project / 'src').mkdir()
            (project / 'libc').mkdir()
            (project / 'Cargo.toml').write_text('[package]\nname="command"\nversion="0.1.0"\nedition="2021"\n')
            (project / 'src/main.rs').write_text('fn main() {}\n')
            archive = project / 'libc/libc.a'
            archive.write_bytes(b'!<arch>\n')
            host = next(line.split(': ')[1] for line in subprocess.check_output(['rustc', '-vV'], text=True).splitlines()
                        if line.startswith('host:'))
            env = {key: value for key, value in os.environ.items()
                   if key not in ('CARGO_ENCODED_RUSTFLAGS', 'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR')}
            env.update(RUSTC_WRAPPER=str(ROOT / 'userspace/programs/image-rustc.py'),
                       RUSTFLAGS=f'{flag}{archive.parent}', **more)
            def fresh():
                done = subprocess.run(['cargo', 'build', '--offline', '--target', host, '--message-format=json'],
                                      cwd=project, env=env, capture_output=True, text=True)
                self.assertEqual(done.returncode, 0, done.stderr)
                # Such as rustc's warning that the wrapper closed Cargo's jobserver.
                self.assertNotIn('warning', done.stderr + done.stdout)
                return [message['fresh'] for message in map(json.loads, done.stdout.splitlines())
                        if message['reason'] == 'compiler-artifact']
            self.assertEqual((fresh(), fresh()), ([False], [True]))
            edited = time.time_ns() + 2_000_000_000
            os.utime(archive, ns=(edited, edited))
            self.assertEqual(fresh(), [False])

    def test_install_validation_rejects_removed_target_despite_stale_executable(self):
        source = (ROOT / 'userspace/programs/build.sh').read_text()
        validation = source[source.index('CURRENT_TARGETS='):source.index('# Check producer names')]
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp)
            stale = project / 'target/x86_64-breenix/release/removed'
            stale.parent.mkdir(parents=True)
            stale.write_bytes(b'old executable')
            metadata = {'packages': [{'manifest_path': str(project / 'Cargo.toml'),
                                     'targets': [{'name': 'current', 'kind': ['bin']}]}]}
            cargo = project / 'cargo'
            cargo.write_text('#!/bin/sh\ncat <<\'JSON\'\n' + json.dumps(metadata) + '\nJSON\n')
            cargo.chmod(0o755)
            env = dict(os.environ, SCRIPT_DIR=str(project), PATH=str(project) + ':' + os.environ['PATH'])
            for name, status in [('current:installed', 0), ('removed', 1), ('renamed', 1)]:
                result = subprocess.run(['bash', '-ec', 'STD_BINARIES=("' + name + '")\n' + validation],
                                        env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, status, result.stderr)
            self.assertTrue(stale.exists())


if __name__ == '__main__':
    unittest.main()
