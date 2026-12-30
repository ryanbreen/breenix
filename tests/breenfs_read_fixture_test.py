"""Exercise the launcher's fixture selection without building or starting QEMU."""
import json
from pathlib import Path
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ReadFixture(unittest.TestCase):
    def test_only_filesystem_gets_the_last_readonly_disk(self):
        source = (ROOT / 'scripts/boot-interactive.sh').read_text()
        self.assertIn('BREENFS_READ_ARGS=()', source)
        block = source.split('BREENFS_READ_ARGS=()', 1)[1].split('# End breenfs read fixture.', 1)[0]
        for mode, suites, enabled in (
            ('suite', 'filesystem', True),
            ('suite', 'filesystem,directories,files-io', True),
            ('suite', 'directories,filesystem,files-io', True),
            ('suite', 'directories,files-io', False),
            ('suite', 'not-filesystem', False),
            ('tests', 'filesystem', False),
            ('default', '', False),
        ):
            with self.subTest(mode=mode, suites=suites):
                script = '''set -euo pipefail
ROOT=/repo
SERIAL_LOG=/run/serial.log
WRITABLE=/run/root.img
run_build() { :; }
python3() { :; }
BREENFS_READ_ARGS=()
'''+block+'''
printf '%s\\n' "${BREENFS_READ_ARGS[@]+${BREENFS_READ_ARGS[@]}}"
'''
                result = subprocess.run(['bash', '-c', script], text=True, capture_output=True,
                                        env={'PATH': '/usr/bin:/bin', 'MODE': mode, 'SUITE': suites,
                                             'ROOT_FS': 'ext2'})
                self.assertEqual(result.returncode, 0, result.stderr)
                args = result.stdout.splitlines() if enabled else result.stdout.strip().splitlines()
                self.assertEqual(args, [
                    '-device', 'virtio-blk-device,drive=breenfs-read', '-drive',
                    'if=none,id=breenfs-read,format=raw,readonly=on,file=/run/breenfs-read.img'
                ] if enabled else [])
        # MMIO allocation descends: placing this first keeps root/home indices intact.
        launch = source[source.index('python3 "$ROOT/scripts/watch-qemu.py"'):]
        fixture = launch.index('${BREENFS_READ_ARGS[@]+"${BREENFS_READ_ARGS[@]}"}')
        self.assertLess(fixture, launch.index('${FIXTURE_ARGS[@]+"${FIXTURE_ARGS[@]}"}'))
        self.assertLess(fixture, launch.index('${CAPTURE_ARGS[@]+"${CAPTURE_ARGS[@]}"}'))
        self.assertLess(fixture, launch.index('-device virtio-blk-device,drive=ext2'))

    def test_a_breenfs_root_filesystem_boot_carries_the_ext2_volume_at_home(self):
        """DEV-363(3): buffer-cache/synced-writes-on-disk reads an ext2 disk; a BreenFS root has no ext2 mount,
        so the boot builds the empty ext2 volume and attaches it in the home slot, which the kernel mounts."""
        source = (ROOT / 'scripts/boot-interactive.sh').read_text()
        block = source.split('BREENFS_READ_ARGS=()', 1)[1].split('# End breenfs read fixture.', 1)[0]
        for root_fs, expected in (
            ('ext2', ([], ['/run/root.img', '/run'])),
            ('breenfs', (['-device', 'virtio-blk-device,drive=home', '-drive',
                          'if=none,id=home,format=raw,file=/run/ext2-fixture.img'],
                         ['/run/root.img', '/run', '--ext2-fixture'])),
        ):
            with self.subTest(root_fs=root_fs):
                script = '''set -euo pipefail
ROOT=/repo
SERIAL_LOG=/run/serial.log
WRITABLE=/run/root.img
run_build() { shift 2; printf 'build %s\\n' "$@"; }
FIXTURE_ARGS=()
'''+block+'''
printf 'arg %s\\n' "${FIXTURE_ARGS[@]+${FIXTURE_ARGS[@]}}"
'''
                result = subprocess.run(['bash', '-c', script], text=True, capture_output=True,
                                        env={'PATH': '/usr/bin:/bin', 'MODE': 'suite', 'SUITE': 'filesystem',
                                             'ROOT_FS': root_fs})
                self.assertEqual(result.returncode, 0, result.stderr)
                lines = result.stdout.splitlines()
                args = [line[4:] for line in lines if line.startswith('arg ') and line != 'arg ']
                built = [line[6:] for line in lines if line.startswith('build ')]
                self.assertEqual((args, built), expected)
        # The home slot is the disk just before root, which the ARM64 kernel probes for /home.
        launch = source[source.index('python3 "$ROOT/scripts/watch-qemu.py"'):]
        home = launch.index('${FIXTURE_ARGS[@]+"${FIXTURE_ARGS[@]}"}')
        self.assertLess(home, launch.index('-device virtio-blk-device,drive=ext2'))


if __name__ == '__main__':
    unittest.main()
