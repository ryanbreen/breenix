"""Read back the Cargo selection on a private ext2 image."""

from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import re
import runpy
import struct
import subprocess
import sys
import tempfile
import unittest

from host_check_inputs import require_paths
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rust_link_image_stage_test import RECORDS, ROOT, STAGE, read_json

PREFIX = '/usr/libexec/breenix/rustc'
# The hosted toolchain's tool target is the E6 capture (scripts/rust-host/e6_toolchain.py).
E6_CAPTURE = {arch: Path(os.environ.get('BREENIX_E6_TOOLCHAIN', Path.home() / 'Library/Caches/breenix-e25/e6' / arch))
              for arch in ('x86_64', 'aarch64')}
CORPUS = '/usr/libexec/breenix/cargo/corpus'
HEADROOM = 64 * 1024 * 1024
PROGRAMS = ROOT / 'userspace/programs/target'


def sha256(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


class CargoImageStageTest(unittest.TestCase):
    def require_built_file(self, path):
        require_paths(self, path)

    def hosted_runtime(self, arch):
        default = PROGRAMS / 'kd'
        if arch == 'aarch64':
            default /= arch
        kd = Path(os.environ.get('BREENIX_KD_BUILD_DIR', default))
        require_paths(self, kd / 'ld-breenix.so', kd / 'libc.so')
        if arch == 'x86_64':
            self.require_built_file(kd / 'build.json')
        return kd

    def test_arm_cargo_image_matches_records_and_size(self):
        self.check_arm_image('cargo')

    def test_arm_rustc_and_cargo_share_hosted_libc(self):
        self.check_arm_image('rustc,cargo')

    def test_arm_self_host_image_matches_records_and_size(self):
        self.check_arm_image('self-host')

    def test_arm_self_host_fixture_keeps_raw_image(self):
        with patch('sys.path', [str(ROOT / 'scripts/rust-host'), *sys.path]):
            fixture = runpy.run_path(str(ROOT / 'scripts/rust-host/selfhost-fixture.py'))['main']
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            repo = root / 'repo'
            (repo / 'toolchain/rust-host/selfhost').mkdir(parents=True)
            (repo / 'toolchain/Cargo.toml').write_text('members = ["bobj"]\n')
            (repo / 'toolchain/Cargo.lock').write_text('')
            (repo / 'build').mkdir()
            for name in ('wonderland', 'breengel'):
                (repo / 'build' / name).symlink_to(ROOT / 'build' / name)
            subprocess.run(['git', 'init', '-q', str(repo)], check=True)
            subprocess.run(['git', '-C', str(repo), 'add', 'toolchain'], check=True)
            subprocess.run(['git', '-C', str(repo), '-c', 'user.name=Fixture',
                            '-c', 'user.email=fixture@example.invalid', 'commit', '-qm', 'Fixture'], check=True)
            tree_ids = {name: subprocess.check_output(['git', '-C', str(repo), 'rev-parse',
                                                       f'HEAD:toolchain/{name}'], text=True).strip()
                        for name in ('Cargo.toml', 'Cargo.lock')}
            (repo / 'toolchain/rust-host/selfhost/aarch64-mac.json').write_text(
                json.dumps({'workspace': tree_ids}))
            formatter = root / 'mkfs'
            formatter.write_text("#!/bin/sh\nsize=$3\npython3 -c 'import sys; open(sys.argv[1], \"wb\").truncate(int(sys.argv[2]))' \"$6\" \"$size\"\nprintf '0 1\\n%s 1\\n' \"$((size / 4096 - 1))\"\n")
            formatter.chmod(0o755)
            disk = root / 'scratch.dat'
            with patch.dict(fixture.__globals__, ROOT=repo, LIBRARIES=[]):
                fixture(root / 'tree', formatter, disk, 'aarch64')
            record = json.loads((root / 'self-host-build.json').read_text())
            image = root / 'tree.img'
            self.assertEqual(image.stat().st_size, record['scratchBytes'])
            packed = disk.read_bytes()
            self.assertEqual(struct.unpack_from('<QQ', packed), (0, 4096))
            self.assertEqual(packed[16:4112], image.read_bytes()[:4096])
            self.assertEqual(record['mac_replay']['sha256'], sha256(
                repo / 'toolchain/rust-host/selfhost/aarch64-mac.json'))

    def test_arm_cargo_selection_rejects_unported_suites(self):
        for suite in ('d1',):
            with self.subTest(suite=suite), redirect_stderr(io.StringIO()) as stderr:
                argv = ['rust_host_stage.py', '--arch', 'aarch64', '--image', 'unused.img',
                        '--suite', f'cargo,{suite}']
                with patch('sys.argv', argv), self.assertRaises(SystemExit) as error:
                    STAGE.main()
                self.assertEqual(error.exception.code, 2)
                self.assertIn(f'hosted {suite} staging requires x86-64', stderr.getvalue())

    def check_arm_image(self, selection):
        kd = self.hosted_runtime('aarch64')
        runtime_libc = sha256(kd / 'libc.so')
        mke2fs, debugfs, dumpe2fs = STAGE.require_e2fsprogs('mke2fs', 'debugfs', 'dumpe2fs')
        k5 = read_json(RECORDS / 'k5/aarch64.json')
        k7 = read_json(RECORDS / 'k7/aarch64.json')
        release = PROGRAMS / 'hosted/aarch64-breenix-hosted/release'
        rust_link = PROGRAMS / 'rust-link/aarch64'
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            image = directory / 'cargo.img'
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-b', '4096', '-F', image, '16M'],
                           check=True, capture_output=True)
            before = image.stat().st_size
            argv = ['rust_host_stage.py', '--arch', 'aarch64', '--image', str(image),
                    '--suite', selection]
            stdout = io.StringIO()
            with patch('sys.argv', argv), redirect_stdout(stdout):
                STAGE.main()

            driver = k5['hosted_link']['driver']
            link_libc = read_json(RECORDS / 'hosted-libc-aarch64.json')['sha256']['libc.so']
            self.assertEqual(link_libc, k5['hosted_link']['libc_sha256'])
            self.assertEqual(link_libc, k7['libc_sha256'])
            expected = {
                '/lib/libc.so': runtime_libc,
                '/lib/ld-breenix.so': sha256(kd / 'ld-breenix.so'),
                f'{PREFIX}/bin/cargo': k7['cargo_sha256'],
                f'{PREFIX}/bin/rustc': k5['hosted_rustc_sha256'],
                f'{PREFIX}/lib/{driver}': k5['hosted_driver_sha256'],
            }
            if 'self-host' not in selection.split(','):
                expected[f'{PREFIX}/bin/bld'] = read_json(rust_link / 'build.json')['files_sha256']['bld']
            e6 = read_json(RECORDS / 'e6/aarch64.json')
            for name in ('libc.a', 'linker.ld'):
                expected[f'{PREFIX}/lib/{name}'] = e6['files_sha256'][f'lib/tools/{name}']
            for name, digest in e6['files_sha256'].items():
                if name.startswith('sysroot/lib/rustlib/aarch64-breenix/'):
                    expected[f'{PREFIX}/{name}'] = digest
            for name, digest in k7['fixture_sha256'].items():
                if name.startswith('corpus/') and 'cargo' in selection.split(','):
                    expected[f'{CORPUS}/{name.removeprefix("corpus/")}'] = digest
            for name, digest in e6['targets'].items():
                expected[f'{PREFIX}/{name}'] = digest
            for suite in selection.split(','):
                runner = f'suite-{suite}'
                expected[f'/sbin/{runner}'] = sha256(release / runner)
            if 'rustc' in selection.split(','):
                for name in ('hello.rs', 'type-error.rs', 'uses-std.rs', 'expect.json'):
                    source = 'expect-aarch64.json' if name == 'expect.json' else name
                    expected[f'{PREFIX}/corpus/{name}'] = sha256(RECORDS / 'k5/corpus' / source)
            self.assertEqual(json.loads(stdout.getvalue()), expected)

            dump = directory / 'readback'
            dump.mkdir()
            subprocess.run([debugfs, '-R', f'rdump / {dump}', image], check=True, capture_output=True)
            files = {f'/{path.relative_to(dump)}': path for path in dump.rglob('*') if path.is_file()}
            self.assertEqual({name: sha256(path) for name, path in files.items()}, expected)
            self.assertEqual([name for name in files if name.endswith('/libc.so')], ['/lib/libc.so'])
            self.check_arm_cargo_imports(files[f'{PREFIX}/bin/cargo'], files['/lib/libc.so'], k7)

            summary = subprocess.check_output([dumpe2fs, '-h', image], text=True,
                                              stderr=subprocess.DEVNULL)
            superblock = dict(line.split(':', 1) for line in summary.splitlines() if ':' in line)
            block_size = int(superblock['Block size'])
            payload = sum(path.stat().st_size for path in files.values())
            blocks, partial = divmod(before + payload + HEADROOM, block_size)
            self.assertEqual(int(superblock['Block count']), blocks + bool(partial))
            self.assertEqual(image.stat().st_size, (blocks + bool(partial)) * block_size)
            self.assertGreaterEqual(int(superblock['Free blocks']) * block_size, HEADROOM)

    def check_arm_cargo_imports(self, cargo, libc, k7):
        libdir = subprocess.check_output(['rustc', '--print', 'target-libdir'], cwd=ROOT,
                                         text=True, timeout=10).strip()
        nm = Path(libdir).parent / 'bin/llvm-nm'
        options = ['--dynamic', '--format=posix']
        undefined = subprocess.check_output([nm, *options, '--undefined-only', cargo], text=True)
        defined = subprocess.check_output([nm, *options, '--defined-only', libc], text=True)
        imports = set(re.findall(r'(?m)^(\S+) U\b', undefined))
        exports = set(re.findall(r'(?m)^(\S+) [A-Z]\b', defined))
        self.assertEqual(imports, set(k7['elf']['strong_imports']))
        self.assertEqual(imports - exports, set())

    def test_combined_selection_stages_one_toolchain(self):
        self.hosted_runtime('x86_64')
        mke2fs, = STAGE.require_e2fsprogs('mke2fs')
        k5 = read_json(RECORDS / 'k5/x86_64.json')
        k7 = read_json(RECORDS / 'k7/x86_64.json')
        e6 = read_json(RECORDS / 'e6/x86_64.json')
        with tempfile.TemporaryDirectory() as temporary:
            image = Path(temporary) / 'combined.img'
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-b', '4096', '-F', image, '16M'],
                           check=True, capture_output=True)
            stdout = io.StringIO()
            argv = ['rust_host_stage.py', '--arch', 'x86_64', '--image', str(image),
                    '--suite', 'rustc,cargo,d1']
            with patch('sys.argv', argv), redirect_stdout(stdout):
                STAGE.main()

            shared = '/usr/libexec/breenix/rustc'
            staged = json.loads(stdout.getvalue())
            for name in ('rustc', 'cargo', 'd1'):
                self.assertIn(f'/sbin/suite-{name}', staged)
            pins = {
                f'{shared}/bin/rustc': k5['hosted_rustc_sha256'],
                f'{shared}/lib/{k5["hosted_link"]["driver"]}': k5['hosted_driver_sha256'],
                f'{shared}/bin/cargo': k7['cargo_sha256'],
                f'{shared}/lib/libc.a': e6['files_sha256']['lib/tools/libc.a'],
                '/lib/libc.so': read_json(RECORDS / 'hosted-libc-x86_64.json')['sha256'],
            }
            for name, digest in e6['files_sha256'].items():
                if name.startswith('sysroot/lib/rustlib/x86_64-breenix/'):
                    pins[f'{shared}/{name}'] = digest
            for path, digest in pins.items():
                with self.subTest(path=path):
                    self.assertEqual([name for name, value in staged.items() if value == digest],
                                     [path])
            self.assertFalse(any('/x86_64-breenix-hosted/' in path for path in staged))
            self.assertEqual(list((image.parent / 'd1').rglob('*')), [],
                             'D1 copied the shared toolchain')

    def test_d1_stages_both_target_specs(self):
        self.hosted_runtime('x86_64')
        mke2fs, = STAGE.require_e2fsprogs('mke2fs')
        pins = read_json(RECORDS / 'e6/x86_64.json')['targets']
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            image = directory / 'root.img'
            debugfs, = STAGE.require_e2fsprogs('debugfs')
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-F', image, '16M'],
                           check=True, capture_output=True)
            argv = ['rust_host_stage.py', '--arch', 'x86_64', '--image', str(image),
                    '--suite', 'd1']
            with patch('sys.argv', argv), redirect_stdout(io.StringIO()):
                STAGE.main()

            # The cross target is explicit, but hosted rustc also resolves its
            # own target through RUST_TARGET_PATH even when Cargo asks for -vV.
            for target in ('x86_64-breenix-hosted', 'x86_64-breenix'):
                name = f'targets/{target}.json'
                with self.subTest(target=target):
                    spec = subprocess.check_output([debugfs, '-R', f'cat {PREFIX}/{name}', image],
                                                   stderr=subprocess.DEVNULL)
                    self.assertEqual(hashlib.sha256(spec).hexdigest(), pins[name])

    def test_rustc_and_cargo_share_hosted_libc(self):
        kd = self.hosted_runtime('x86_64')
        mke2fs, debugfs = STAGE.require_e2fsprogs('mke2fs', 'debugfs')
        k5 = read_json(RECORDS / 'k5/x86_64.json')
        k7 = read_json(RECORDS / 'k7/x86_64.json')
        with tempfile.TemporaryDirectory() as temporary:
            image = Path(temporary) / 'rustc-and-cargo.img'
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-b', '4096', '-F', image, '16M'],
                           check=True, capture_output=True)
            stdout = io.StringIO()
            argv = ['rust_host_stage.py', '--arch', 'x86_64', '--image', str(image),
                    '--suite', 'rustc,cargo']
            with patch('sys.argv', argv), redirect_stdout(stdout):
                STAGE.main()

            staged = json.loads(stdout.getvalue())
            self.assertIn('/sbin/suite-rustc', staged)
            self.assertIn('/sbin/suite-cargo', staged)
            libc = sha256(kd / 'libc.so')
            self.assertEqual(staged['/lib/libc.so'], libc)
            with subprocess.Popen([debugfs, '-R', 'cat /lib/libc.so', image],
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as readback:
                self.assertEqual(hashlib.file_digest(readback.stdout, 'sha256').hexdigest(), libc)
                self.assertEqual(readback.wait(), 0)
            self.assertEqual(staged[f'{PREFIX}/bin/rustc'], k5['hosted_rustc_sha256'])
            driver = k5['hosted_link']['driver']
            self.assertEqual(staged[f'{PREFIX}/lib/{driver}'], k5['hosted_driver_sha256'])
            self.assertEqual(staged[f'{PREFIX}/bin/cargo'], k7['cargo_sha256'])

    def test_cargo_image_matches_records_and_size(self):
        kd = self.hosted_runtime('x86_64')
        suite = PROGRAMS / 'hosted/x86_64-breenix-hosted/release/suite-cargo'
        self.require_built_file(suite)
        mke2fs, debugfs, dumpe2fs = STAGE.require_e2fsprogs('mke2fs', 'debugfs', 'dumpe2fs')
        cache = Path(os.environ.get('BREENIX_RUSTC_PORT_BUILDS', ROOT / 'build/rustc-port'))
        capture = E6_CAPTURE['x86_64']
        sysroot = Path(os.environ.get('BREENIX_K5_SYSROOT', capture / 'sysroot'))
        k7_stage = Path(os.environ.get('BREENIX_K7_STAGE', cache / 'k7/stage1'))
        rustc = PROGRAMS / 'rustc/x86_64'
        rust_link = PROGRAMS / 'rust-link/x86_64'
        k5 = read_json(RECORDS / 'k5/x86_64.json')
        e6 = read_json(RECORDS / 'e6/x86_64.json')
        k7 = read_json(RECORDS / 'k7/x86_64.json')
        driver = k5['hosted_link']['driver']
        linker = 'lib/tools/linker.ld'
        libc = 'lib/tools/libc.a'
        corpus = RECORDS / 'k7/corpus'
        entries = {
            '/sbin/suite-cargo': (suite, sha256(suite)),
            '/lib/ld-breenix.so': (kd / 'ld-breenix.so', read_json(kd / 'build.json')['ld-breenix.so']),
            '/lib/libc.so': (kd / 'libc.so', read_json(RECORDS / 'hosted-libc-x86_64.json')['sha256']),
            f'{PREFIX}/bin/cargo': (k7_stage / 'bin/cargo', k7['cargo_sha256']),
            f'{PREFIX}/bin/rustc': (rustc / 'rustc', k5['hosted_rustc_sha256']),
            f'{PREFIX}/lib/{driver}': (rustc / driver, k5['hosted_driver_sha256']),
            f'{PREFIX}/bin/bld': (rust_link / 'bld',
                                  read_json(rust_link / 'build.json')['files_sha256']['bld']),
            f'{PREFIX}/lib/linker.ld': (capture / linker, e6['files_sha256'][linker]),
            f'{PREFIX}/lib/libc.a': (capture / libc, e6['files_sha256'][libc]),
        }
        for name, digest in e6['files_sha256'].items():
            if name.startswith('sysroot/lib/rustlib/x86_64-breenix/'):
                entries[f'{PREFIX}/{name}'] = (capture / name, digest)
        for name in ('x86_64-breenix.json', 'x86_64-breenix-hosted.json'):
            target = ROOT / name
            entries[f'{PREFIX}/targets/{name}'] = (target, e6['targets'][f'targets/{name}'])
        for source in corpus.rglob('*'):
            if source.is_file():
                entries[f'{CORPUS}/{source.relative_to(corpus)}'] = (source, sha256(source))

        with tempfile.TemporaryDirectory() as temporary:
            image = Path(temporary) / 'cargo.img'
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-b', '4096', '-F', image, '16M'],
                           check=True, capture_output=True)
            before = image.stat().st_size
            argv = ['rust_host_stage.py', '--arch', 'x86_64', '--image', str(image), '--suite', 'cargo']
            stdout = io.StringIO()
            with patch('sys.argv', argv), redirect_stdout(stdout):
                STAGE.main()

            self.assertEqual(json.loads(stdout.getvalue() or '{}'),
                             {path: digest for path, (_, digest) in entries.items()})
            for path, (_, digest) in entries.items():
                with self.subTest(path=path), subprocess.Popen(
                    [debugfs, '-R', f'cat {path}', image], stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL,
                ) as readback:
                    self.assertEqual(hashlib.file_digest(readback.stdout, 'sha256').hexdigest(), digest)
                    self.assertEqual(readback.wait(), 0)


            summary = subprocess.check_output([dumpe2fs, '-h', image], text=True,
                                              stderr=subprocess.DEVNULL)
            superblock = dict(line.split(':', 1) for line in summary.splitlines() if ':' in line)
            block_size = int(superblock['Block size'])
            payload = sum(source.stat().st_size for source, _ in entries.values())
            blocks, partial = divmod(before + payload + HEADROOM, block_size)
            self.assertEqual(image.stat().st_size, (blocks + bool(partial)) * block_size)
            self.assertGreaterEqual(int(superblock['Free blocks']) * block_size, HEADROOM)


if __name__ == '__main__':
    unittest.main(verbosity=2)
