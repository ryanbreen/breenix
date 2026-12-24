"""K6 suite table and fresh Mac bld replay contract."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib
import unittest

from host_check_inputs import require_paths

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = Path(os.environ.get('BREENIX_K6_FIXTURE', ROOT / 'build/rustc-port/k6/fixture'))

AARCH64_FIXTURE = Path(os.environ.get('BREENIX_K6_AARCH64_FIXTURE', Path.home() / 'Library/Caches/breenix-e25/k6/aarch64'))

class RustLinkSuite(unittest.TestCase):
    def test_aarch64_rust_link_build(self):
        require_paths(self, Path(os.environ.get('BREENIX_RUST_FORK_LIBRARY', ROOT / 'rust-fork/library')) / 'Cargo.toml')
        library = subprocess.check_output([ROOT / 'scripts/rust-fork.sh', 'e6-library'],
                                          cwd=ROOT, text=True).strip()
        subprocess.run([str(ROOT / 'userspace/programs/build.sh'), '--arch', 'aarch64', '--rust-link'],
                       cwd=ROOT, env=dict(os.environ, BREENIX_RUST_FORK_LIBRARY=library), check=True)
        output = ROOT / 'userspace/programs/target/rust-link/aarch64'
        record = json.loads((output / 'build.json').read_text())
        rustc = Path(subprocess.check_output(['rustup', 'which', 'rustc'],
                                             cwd=ROOT / 'toolchain', text=True).strip())
        def digest(path):
            with path.open('rb') as stream:
                return hashlib.file_digest(stream, 'sha256').hexdigest()
        pin = tomllib.loads((ROOT / 'rust-fork.toml').read_text())['commit']
        overlay = digest(ROOT / 'toolchain/targets/e6/std-thread-stack-min.patch')
        self.assertEqual(record['target'], 'aarch64-breenix')
        self.assertEqual(record['cargo_package'], 'bld')
        self.assertEqual(record['rust_fork_commit'], f'{pin}-{overlay[:16]}')
        self.assertEqual(record['stage0'], {
            'version': subprocess.check_output([str(rustc), '--version'], text=True).strip(),
            'sha256': digest(rustc),
        })
        self.assertEqual(record['bld_libc_sha256'], digest(
            ROOT / 'libs/libbreenix-libc/target/aarch64-breenix/release/libc.a'))
        self.assertEqual(record['files_sha256'], {
            name: digest(output / name) for name in ('bld', 'suite-rust-link')
        })

    def test_suite_and_replay(self):
        manifest = json.loads((ROOT / 'docs/suites/rust-link.json').read_text())
        source = (ROOT / 'userspace/programs/src/suite_rust_link.rs').read_text()
        ids = re.findall(r'case\("([^"]+)"', source)
        self.assertEqual(ids, ['links-tool-target', 'links-hosted-unwind', 'rlib-members-skipped'])
        self.assertEqual(ids, [case['id'] for case in manifest['categories'][0]['cases']])
        self.assertEqual(manifest['categories'][0]['id'], 'rust-link')
        expect = json.loads((ROOT / 'toolchain/rust-host/k6/expect.json').read_text())
        record = json.loads((ROOT / 'toolchain/rust-host/k6/x86_64.json').read_text())
        bld = Path(os.environ.get('BREENIX_K6_BLD', ROOT / 'toolchain/target/release/bld')).resolve()
        require_paths(self, FIXTURE / "lib/tools/libc.a")
        if not bld.is_file() and "BREENIX_K6_BLD" not in os.environ:
            subprocess.run(["cargo", "build", "--release", "-Zunstable-options", "--lockfile-path=target/Cargo.lock",
                            "-p", "bld"], cwd=ROOT / "toolchain", check=True)
        require_paths(self, bld)
        with tempfile.TemporaryDirectory() as directory:
            for name in ('panic-abort', 'catch-unwind'):
                args = record['links'][name]['argv'].copy()
                output = Path(directory) / name
                args[args.index('-o') + 1] = str(output)
                subprocess.run([str(bld), *args], cwd=FIXTURE, env={}, check=True)
                self.assertEqual(hashlib.sha256(output.read_bytes()).hexdigest(), expect[name]['bld_sha256'])
                reference = FIXTURE / record['links'][name]['argv'][record['links'][name]['argv'].index('-o') + 1]
                self.assertEqual(hashlib.sha256(reference.read_bytes()).hexdigest(), expect[name]['reference_sha256'])

    def test_rlib_members_skipped(self):
        records = ROOT / 'toolchain/rust-host/k6'
        expect = json.loads((records / 'expect.json').read_text())
        record = json.loads((records / 'x86_64.json').read_text())
        bld = Path(os.environ.get('BREENIX_K6_BLD', ROOT / 'toolchain/target/release/bld')).resolve()
        metadata = records / expect['metadata']['archive']
        control = expect['control']
        require_paths(self, FIXTURE / "lib/tools/libc.a")
        if not bld.is_file() and "BREENIX_K6_BLD" not in os.environ:
            subprocess.run(["cargo", "build", "--release", "-Zunstable-options", "--lockfile-path=target/Cargo.lock",
                            "-p", "bld"], cwd=ROOT / "toolchain", check=True)
        require_paths(self, bld)
        with tempfile.TemporaryDirectory() as directory:
            args = record['links']['panic-abort']['argv'].copy()
            destination = args.index('-o') + 1
            positive = Path(directory) / 'positive'
            args[destination] = str(positive)
            subprocess.run([str(bld), *args, '--whole-archive', str(metadata), '--no-whole-archive'],
                           cwd=FIXTURE, env={}, check=True)
            self.assertEqual(hashlib.sha256(positive.read_bytes()).hexdigest(),
                             expect['panic-abort']['bld_sha256'])

            negative = Path(directory) / 'control'
            args[destination] = str(negative)
            args[args.index(control['original'])] = control['archive']
            result = subprocess.run([str(bld), *args], cwd=FIXTURE, env={}, capture_output=True)
            self.assertGreater(result.returncode, 0)
            self.assertEqual(result.stderr, control['diagnostic'].encode())
            self.assertFalse(negative.exists())

    def test_aarch64_suite_and_replay(self):
        manifest = json.loads((ROOT / 'docs/suites/rust-link.json').read_text())
        source = (ROOT / 'userspace/programs/src/suite_rust_link.rs').read_text()
        ids = re.findall(r'case\("([^"]+)"', source)
        self.assertEqual(ids, ['links-tool-target', 'links-hosted-unwind', 'rlib-members-skipped'])
        self.assertEqual(ids, [case['id'] for case in manifest['categories'][0]['cases']])
        self.assertEqual(manifest['categories'][0]['id'], 'rust-link')
        expect = json.loads((ROOT / 'toolchain/rust-host/k6/expect-aarch64.json').read_text())
        record = json.loads((ROOT / 'toolchain/rust-host/k6/aarch64.json').read_text())
        bld = Path(os.environ.get('BREENIX_K6_BLD', ROOT / 'toolchain/target/release/bld')).resolve()
        require_paths(self, AARCH64_FIXTURE / "lib/tools/libc.a")
        if not bld.is_file() and "BREENIX_K6_BLD" not in os.environ:
            subprocess.run(["cargo", "build", "--release", "-Zunstable-options", "--lockfile-path=target/Cargo.lock",
                            "-p", "bld"], cwd=ROOT / "toolchain", check=True)
        require_paths(self, bld)
        with tempfile.TemporaryDirectory() as directory:
            for name in ('panic-abort', 'catch-unwind'):
                args = record['links'][name]['argv'].copy()
                output = Path(directory) / name
                args[args.index('-o') + 1] = str(output)
                subprocess.run([str(bld), *args], cwd=AARCH64_FIXTURE, env={}, check=True)
                self.assertEqual(hashlib.sha256(output.read_bytes()).hexdigest(), expect[name]['bld_sha256'])
                reference = AARCH64_FIXTURE / record['links'][name]['argv'][record['links'][name]['argv'].index('-o') + 1]
                self.assertEqual(hashlib.sha256(reference.read_bytes()).hexdigest(), expect[name]['reference_sha256'])

    def test_aarch64_rlib_members_skipped(self):
        records = ROOT / 'toolchain/rust-host/k6'
        expect = json.loads((records / 'expect-aarch64.json').read_text())
        record = json.loads((records / 'aarch64.json').read_text())
        bld = Path(os.environ.get('BREENIX_K6_BLD', ROOT / 'toolchain/target/release/bld')).resolve()
        metadata = records / expect['metadata']['archive']
        control = expect['control']
        require_paths(self, AARCH64_FIXTURE / "lib/tools/libc.a")
        if not bld.is_file() and "BREENIX_K6_BLD" not in os.environ:
            subprocess.run(["cargo", "build", "--release", "-Zunstable-options", "--lockfile-path=target/Cargo.lock",
                            "-p", "bld"], cwd=ROOT / "toolchain", check=True)
        require_paths(self, bld)
        with tempfile.TemporaryDirectory() as directory:
            args = record['links']['panic-abort']['argv'].copy()
            destination = args.index('-o') + 1
            positive = Path(directory) / 'positive'
            args[destination] = str(positive)
            subprocess.run([str(bld), *args, '--whole-archive', str(metadata), '--no-whole-archive'],
                           cwd=AARCH64_FIXTURE, env={}, check=True)
            self.assertEqual(hashlib.sha256(positive.read_bytes()).hexdigest(),
                             expect['panic-abort']['bld_sha256'])

            negative = Path(directory) / 'control'
            args[destination] = str(negative)
            args[args.index(control['original'])] = control['archive']
            result = subprocess.run([str(bld), *args], cwd=AARCH64_FIXTURE, env={}, capture_output=True)
            self.assertGreater(result.returncode, 0)
            self.assertEqual(result.stderr, control['diagnostic'].encode())
            self.assertFalse(negative.exists())


if __name__ == "__main__":
    unittest.main()
