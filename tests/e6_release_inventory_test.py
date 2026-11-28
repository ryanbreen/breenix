#!/usr/bin/env python3
"""An image is packed only from a complete E6 generation (E6 plan, PR 4 check).

userspace/programs/build.sh records the installed ELFs, the producers' expected
inventory and the generation's inputs. create_ext2_disk.sh and every prebuilt
consumer run `userspace-manifest.py check` before packing, so an omitted
executable, a stale or legacy libc archive or a legacy target refuses the image
while the previous one stays in place.
"""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
MARKER = '__breenix_init_auxv'


def gnu_archive(*names):
    """A GNU ar archive holding only its symbol index (the `/` member)."""
    strings = b''.join(name.encode() + b'\0' for name in names)
    body = len(names).to_bytes(4, 'big') + b''.join((68).to_bytes(4, 'big') for _ in names) + strings
    if len(body) % 2:
        body += b'\n'
    header = b'/'.ljust(16) + b'0'.ljust(12) + b'0'.ljust(6) + b'0'.ljust(6) + b'0'.ljust(8)
    header += str(len(body)).encode().ljust(10) + b'`\n'
    return b'!<arch>\n' + header + body


class ReleaseInventory(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)
        (self.repo / 'scripts').mkdir()
        for name in ('userspace-manifest.py', 'userspace_generation.py'):
            shutil.copy(ROOT / 'scripts' / name, self.repo / 'scripts')
        shutil.copytree(ROOT / 'toolchain/targets/e6', self.repo / 'toolchain/targets/e6')
        for name in ('x86_64-breenix', 'x86_64-breenix-c', 'x86_64-breenix-hosted'):
            shutil.copy(ROOT / 'toolchain/targets/e6' / f'{name}.json', self.repo / f'{name}.json')
        self.archives = [self.repo / f'libs/libbreenix-libc/target/{name}/release/libc.a'
                         for name in ('x86_64-breenix', 'x86_64-breenix-c')]
        for archive in self.archives:
            archive.parent.mkdir(parents=True)
            archive.write_bytes(gnu_archive(MARKER, 'memcpy'))
        self.elfs = self.repo / 'userspace/programs'
        (self.elfs / 'src').mkdir(parents=True)
        (self.elfs / 'src/init.rs').write_text('fn main() {}\n')
        for name in ('init', 'bsh', 'libc-busybox'):
            (self.elfs / f'{name}.elf').write_bytes(b'\x7fELF ' + name.encode())
        # As in the repository, build outputs are not sources.
        (self.repo / '.gitignore').write_text('**/target/*\n')
        subprocess.run(['git', 'init', '-q', str(self.repo)], check=True)

    def tool(self, *args):
        return subprocess.run(['python3', str(self.repo / 'scripts/userspace-manifest.py'), *args,
                               '--arch', 'x86_64'], capture_output=True, text=True)

    def write(self, *expected):
        return self.tool('write', '--expected', *(expected or ('init', 'bsh', 'libc-busybox')))

    def assert_refused(self, result, reason):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(reason, result.stderr)

    def test_complete_generation_is_recorded_and_accepted(self):
        self.assertEqual(self.write().returncode, 0, self.write().stderr)
        manifest = json.loads((self.elfs / '.userspace-manifest.json').read_text())
        generation = manifest['generation']
        self.assertEqual(generation['name'], 'e6')
        self.assertEqual(set(generation['targets']),
                         {'x86_64-breenix', 'x86_64-breenix-c', 'x86_64-breenix-hosted'})
        self.assertEqual(len(generation['libc']), 2)
        self.assertEqual(manifest['expected'], ['bsh', 'init', 'libc-busybox'])
        self.assertEqual(self.tool('check').returncode, 0)

    def test_omitted_executable_is_refused(self):
        (self.elfs / 'bsh.elf').unlink()
        self.assert_refused(self.write(), 'bsh.elf')
        self.assertFalse((self.elfs / '.userspace-manifest.json').exists())
        (self.elfs / 'bsh.elf').write_bytes(b'\x7fELF bsh')
        self.assertEqual(self.write().returncode, 0)
        (self.elfs / 'bsh.elf').unlink()
        self.assert_refused(self.tool('check'), 'bsh.elf')

    def test_legacy_libc_archive_is_refused(self):
        self.archives[1].write_bytes(gnu_archive('memcpy'))
        self.assert_refused(self.write(), 'x86_64-breenix-c/release/libc.a')

    def test_archive_changed_after_the_link_is_refused(self):
        self.assertEqual(self.write().returncode, 0)
        self.archives[0].write_bytes(gnu_archive(MARKER, 'memcpy', 'memmove'))
        self.assert_refused(self.tool('check'), 'x86_64-breenix/release/libc.a')

    def test_pack_without_the_build_outputs_uses_the_recorded_archives(self):
        # The metal gate mounts libc's target directory only while build.sh runs, then
        # packs from the same tree. The archives were verified when the manifest was written.
        self.assertEqual(self.write().returncode, 0)
        shutil.rmtree(self.repo / 'libs/libbreenix-libc/target')
        result = self.tool('check')
        self.assertEqual(result.returncode, 0, result.stderr)
        # An expected ELF is still required, and the targets are still checked.
        (self.elfs / 'bsh.elf').unlink()
        self.assert_refused(self.tool('check'), 'bsh.elf')

    def test_legacy_target_is_refused(self):
        spec = self.repo / 'x86_64-breenix.json'
        legacy = json.loads(spec.read_text())
        legacy['features'] = '-mmx,-sse,+soft-float'
        legacy['rustc-abi'] = 'x86-softfloat'
        spec.write_text(json.dumps(legacy))
        self.assert_refused(self.write(), 'x86_64-breenix.json')


class BundleLibc(unittest.TestCase):
    """A toolchain bundle carries the E6 headers, so its libc.a must be the E6 archive."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.temp = Path(temp.name)

    def archive(self, *names):
        path = self.temp / f'libc-{len(names)}.a'
        path.write_bytes(gnu_archive(*names))
        return path

    def test_seal_refuses_a_legacy_libc_archive(self):
        for names, refused in (((MARKER, 'memcpy'), False), (('memcpy',), True)):
            bundle = self.temp / f'bundle-{refused}'
            libc = bundle / 'root/opt/breenix-dev/25.2/lib/libc.a'
            libc.parent.mkdir(parents=True)
            libc.write_bytes(gnu_archive(*names))
            sealed = subprocess.run(['python3', str(ROOT / 'scripts/toolchain-image.py'), 'seal', str(bundle),
                                     '0' * 40, 'x86_64', '--tool-record', str(self.temp / 'tools.json')],
                                    capture_output=True, text=True)
            self.assertNotEqual(sealed.returncode, 0)
            self.assertEqual('not an E6 libc archive' in sealed.stderr, refused, sealed.stderr)

    def test_bundle_builder_refuses_an_unmarked_libc_before_building(self):
        for names, refused in (((MARKER, 'memcpy'), False), (('memcpy',), True)):
            env = {key: value for key, value in __import__('os').environ.items()
                   if not key.startswith('BREENIX_TOOLCHAIN_')}
            built = subprocess.run([str(ROOT / 'scripts/build-toolchain.sh'), '--arch', 'x86_64',
                                    '--output', str(self.temp / f'out-{refused}'),
                                    '--libc', str(self.archive(*names))],
                                   capture_output=True, text=True, env=env)
            self.assertNotEqual(built.returncode, 0)
            self.assertEqual('not an E6 libc archive' in built.stderr, refused, built.stderr)
            self.assertFalse((self.temp / f'out-{refused}').exists())


if __name__ == '__main__':
    unittest.main()
