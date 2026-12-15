"""Host checks for the development VM wrapper; no VM is started."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'scripts'))
import devvm


class DevVmTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.vm = devvm.DevVm(Path(temporary.name), port=2345)
        self.vm.run.mkdir()
        (self.vm.run / '.breenix-vm-keep').touch()

    def test_the_generated_connection_is_loopback_and_checks_the_staged_key(self):
        self.vm.write_connection('fixture', 'ssh-ed25519 AAAAfixture root@breenix\n')
        resolved = dict(line.split(' ', 1) for line in subprocess.run(
            ['/usr/bin/ssh', '-G', '-F', self.vm.ssh_config, devvm.ALIAS],
            check=True, capture_output=True, text=True).stdout.splitlines() if ' ' in line)
        self.assertEqual((resolved['hostname'], resolved['port'], resolved['user']), ('127.0.0.1', '2345', 'fixture'))
        self.assertEqual(resolved['stricthostkeychecking'], 'true')
        self.assertEqual(resolved['userknownhostsfile'], str(self.vm.known_hosts))
        self.assertEqual(self.vm.known_hosts.read_text(), f'{resolved["hostkeyalias"]} ssh-ed25519 AAAAfixture\n')

    def stop(self, sync_status, **options):
        with patch.object(self.vm, 'qemu', return_value=1), \
                patch.object(self.vm, 'guest', return_value=subprocess.CompletedProcess([], sync_status)) as guest, \
                patch.object(devvm.subprocess, 'run') as run:
            try:
                devvm.stop(self.vm, **options)
            finally:
                self.commands = [call.args[0] for call in run.call_args_list]
                self.synced = guest.called

    def test_stop_never_cuts_power_over_a_failed_sync_unless_forced(self):
        with self.assertRaisesRegex(ValueError, 'left running'):
            self.stop(1)
        self.assertEqual(self.commands, [])
        for status, options in ((0, {}), (1, {'force': True})):
            self.stop(status, **options)
            # A guest that hangs in sync must still be stoppable.
            self.assertEqual(self.synced, not options)
            command, = self.commands
            self.assertEqual(command[1:], ['qemu', 'stop', '--run-dir', self.vm.run, '--keep'])

    def test_the_boot_intent_writes_both_volumes_as_the_persistent_target(self):
        system, home = '11111111-1111-4111-8111-111111111111', '22222222-2222-4222-8222-222222222222'
        # kernel/src/fs/vfs/boot.rs refuses a writable /home to every other target.
        self.assertEqual(devvm.boot_intent({'breenfs-system': system, 'breenfs-home': home}).decode().splitlines(),
                         ['BREENIX-BOOT 3', 'target persistent', f'mount {system} / rw', f'mount {home} /home rw'])

    def test_build_never_replaces_an_existing_vm(self):
        (self.vm.run / 'home.img').write_bytes(b'work')
        with patch.object(devvm.subprocess, 'run') as run, self.assertRaisesRegex(ValueError, 'not rebuilt in place'):
            devvm.build(self.vm, Path('unused'))
        run.assert_not_called()
        self.assertEqual((self.vm.run / 'home.img').read_bytes(), b'work')


if __name__ == '__main__':
    unittest.main()
