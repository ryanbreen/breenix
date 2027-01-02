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
        for name in ('init', 'bsh', 'libc-stdio_test'):
            (self.elfs / f'{name}.elf').write_bytes(b'\x7fELF ' + name.encode())
        # As in the repository, build outputs are not sources.
        (self.repo / '.gitignore').write_text('**/target/*\n')
        subprocess.run(['git', 'init', '-q', str(self.repo)], check=True)

    def tool(self, *args):
        return subprocess.run(['python3', str(self.repo / 'scripts/userspace-manifest.py'), *args,
                               '--arch', 'x86_64'], capture_output=True, text=True)

    def write(self, *expected):
        return self.tool('write', '--expected', *(expected or ('init', 'bsh', 'libc-stdio_test')))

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
        self.assertEqual(manifest['expected'], ['bsh', 'init', 'libc-stdio_test'])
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

    def test_the_checked_generation_is_written_for_the_seed(self):
        record = self.repo / 'record.json'
        self.assert_refused(self.tool('check', '--generation-record', str(record)), 'no userspace manifest')
        self.assertFalse(record.exists())
        self.assertEqual(self.write().returncode, 0)
        self.assertEqual(self.tool('check', '--generation-record', str(record)).returncode, 0)
        manifest = json.loads((self.elfs / '.userspace-manifest.json').read_text())
        self.assertEqual(json.loads(record.read_text()),
                         {'arch': 'x86_64', 'generation': manifest['generation'], 'breengel': None, 'guskit': None,
                          'wonderland': None})
        # Both seed builders install it where suite staging reads it.
        source = (ROOT / 'scripts/create_ext2_disk.sh').read_text()
        self.assertIn('--generation-record "$GENERATION_RECORD"', source)
        self.assertIn('cp /generation-record /mnt/ext2/' + SeedGeneration.RECORD, source)
        self.assertIn('cp "$GENERATION_RECORD" "$MOUNT_DIR/' + SeedGeneration.RECORD + '"', source)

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


class SeedPublication(unittest.TestCase):
    """create_ext2_disk.sh packs into a private partial file and replaces the published seed
    only after the layout check passes, so a failed or interrupted pack leaves it in place."""

    def test_the_published_seed_is_replaced_only_after_the_layout_check(self):
        source = (ROOT / 'scripts/create_ext2_disk.sh').read_text()
        lines = source.splitlines()
        published = ('$TARGET_DIR/ext2-aarch64.img', '$TARGET_DIR/ext2.img')
        for path in published:
            self.assertIn(f'SEED_FILE="{path}"', source)
        # The dd, mke2fs, mount and ext2-owners lines name OUTPUT_FILE, not SEED_FILE.
        writers = [line for line in lines if any(step in line for step in (
            'dd if=/dev/zero', 'mke2fs ', 'mount "', 'mount /work', 'ext2-owners.py'))]
        self.assertTrue(writers)
        for line in writers:
            self.assertNotIn('SEED_FILE', line)
        self.assertIn('OUTPUT_FILE="$TARGET_DIR/.$(basename "$SEED_FILE").partial"', source)
        layout = source.index('check-layout.py" "$OUTPUT_FILE"')
        publish = source.index('mv -f "$OUTPUT_FILE" "$SEED_FILE"')
        self.assertLess(layout, publish)
        # The metal builder packs from testdata/ext2.img: its copy goes through a partial
        # file beside it and a rename, so an interrupted copy leaves the previous seed.
        self.assertIn('TESTDATA_PARTIAL="$(dirname "$TESTDATA_FILE")/.$(basename "$TESTDATA_FILE").partial"',
                      source)
        copy = source.index('cp "$SEED_FILE" "$TESTDATA_PARTIAL"')
        self.assertLess(publish, copy)
        self.assertLess(copy, source.index('mv -f "$TESTDATA_PARTIAL" "$TESTDATA_FILE"'))
        self.assertIn('/testdata/.*.partial', (ROOT / '.gitignore').read_text().splitlines())
        # SEED_FILE appears only in its assignment, the mv, the testdata copy and the size line.
        destinations = [line for line in lines if 'SEED_FILE' in line
                        and not line.lstrip().startswith(('#', 'echo', 'SEED_FILE=', 'OUTPUT_FILE='))]
        self.assertEqual(sorted(line.strip() for line in destinations),
                         sorted(['mv -f "$OUTPUT_FILE" "$SEED_FILE"', 'cp "$SEED_FILE" "$TESTDATA_PARTIAL"',
                                 'SIZE=$(ls -lh "$SEED_FILE" | awk \'{print $5}\')']))
        # TESTDATA_FILE is written only by that rename, and only for x86-64: the ARM64
        # seed stays out of testdata/, which host checks pack (#3624).
        writes = [line.strip() for line in lines if 'TESTDATA_FILE' in line
                  and not line.lstrip().startswith(('#', 'echo', 'TESTDATA_FILE=', 'TESTDATA_PARTIAL='))]
        self.assertEqual(writes, ['if [[ -n "$TESTDATA_FILE" ]]; then',
                                  'mv -f "$TESTDATA_PARTIAL" "$TESTDATA_FILE"'])
        self.assertIn('TESTDATA_FILE="$PROJECT_ROOT/testdata/ext2.img"', source)
        self.assertNotIn('TESTDATA_FILE="$PROJECT_ROOT/testdata/ext2-aarch64.img"', source)


class SeedGeneration(unittest.TestCase):
    """create_ext2_disk.sh records the generation the seed's userspace was linked in, and
    suite staging installs an E6 toolchain bundle only into an E6 seed of its architecture."""
    RECORD = 'usr/lib/breenix/userspace-generation.json'

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.temp = Path(temp.name)
        self.bundle = self.temp / 'bundle'
        self.bundle.mkdir()

    def seed(self, name, record):
        tree = self.temp / f'{name}-tree'
        (tree / 'sbin').mkdir(parents=True)
        (tree / 'sbin/init').write_bytes(b'\x7fELF init')
        if record is not None:
            (tree / self.RECORD).parent.mkdir(parents=True)
            (tree / self.RECORD).write_text(json.dumps(record))
        image = self.temp / f'{name}.img'
        mke2fs = shutil.which('mke2fs') or '/opt/homebrew/opt/e2fsprogs/sbin/mke2fs'
        subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', str(tree), str(image), '4M'], check=True)
        return image

    def stage(self, image, arch='x86_64'):
        return subprocess.run(['python3', str(ROOT / 'scripts/toolchain-image.py'), 'stage', str(image),
                               str(self.temp / 'work.img'), '--arch', arch, '--suite', 'toolchain',
                               '--toolchain-bundle', str(self.bundle)], capture_output=True, text=True)

    def test_a_pre_e6_seed_is_refused_for_an_e6_bundle(self):
        e6 = {'arch': 'x86_64', 'generation': {'name': 'e6', 'targets': {}, 'libc': {}}}
        for name, record, arch, refused in (
                ('e6', e6, 'x86_64', False),
                ('legacy', None, 'x86_64', True),
                ('other-name', {**e6, 'generation': {'name': 'legacy'}}, 'x86_64', True),
                ('other-arch', e6, 'aarch64', True)):
            staged = self.stage(self.seed(name, record), arch)
            self.assertNotEqual(staged.returncode, 0)
            self.assertEqual('not an E6 seed' in staged.stderr, refused, (name, staged.stderr))
            self.assertFalse((self.temp / 'work.img').exists())

    def test_a_bundle_sealed_with_a_pre_e6_libc_is_refused_at_staging(self):
        # A bundle sealed before seal checked its libc.a still reaches staging.
        e6 = {'arch': 'x86_64', 'generation': {'name': 'e6', 'targets': {}, 'libc': {}}}
        seed = self.seed('e6', e6)
        libc = self.bundle / 'root/opt/breenix-dev/25.2/lib/libc.a'
        libc.parent.mkdir(parents=True)
        for names, refused in (((MARKER, 'memcpy'), False), (('memcpy',), True)):
            libc.write_bytes(gnu_archive(*names))
            staged = self.stage(seed)
            self.assertNotEqual(staged.returncode, 0)
            self.assertEqual('not an E6 libc archive' in staged.stderr, refused, (names, staged.stderr))
            self.assertFalse((self.temp / 'work.img').exists())


if __name__ == '__main__':
    unittest.main()
