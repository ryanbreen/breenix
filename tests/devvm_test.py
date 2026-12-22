"""Host checks for the development VM wrapper; no VM is started."""
import json
import os
from pathlib import Path
import shutil
import signal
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
        launcher = self.vm.base / 'vm-persistent.sh'
        shutil.copyfile(Path(__file__).with_name('devvm_launcher.py'), launcher)
        launcher.chmod(0o700)
        self.enterContext(patch.object(devvm, 'LAUNCHER', launcher))

    def test_relative_base_stays_absolute_in_connections(self):
        vm = devvm.DevVm(os.path.relpath(self.vm.base))
        vm.write_connection('fixture', 'ssh-ed25519 fixture')
        self.assertEqual(vm.ssh_config, self.vm.ssh_config)
        self.assertIn(str(self.vm.known_hosts), vm.ssh_config.read_text())

    def test_only_a_dead_launchers_lock_is_reclaimed(self):
        lock = self.vm.run / 'boot.lock'
        lock.mkdir()
        self.vm.launcher_pid.write_text('2147483647\n')
        with patch.object(self.vm, 'qemu', return_value=None), \
                patch.object(self.vm, 'processes', return_value=[]), \
                patch.object(devvm.subprocess, 'Popen', side_effect=OSError('at launch')), \
                self.assertRaisesRegex(OSError, 'at launch'):
            devvm.start(self.vm)
        self.assertFalse(lock.exists())

    def test_live_queue_blocks_a_second_start_and_stop_cancels_it(self):
        vm = self.vm
        with subprocess.Popen([devvm.LAUNCHER, 'qemu', 'boot', '--run-dir', vm.run],
                              stdout=subprocess.PIPE, text=True) as child:
            try:
                self.assertEqual(child.stdout.readline().strip(), 'queued')
                vm.launcher_pid.write_text(f'{child.pid}\n')
                (vm.run / 'queued').touch()
                with self.assertRaisesRegex(ValueError, 'already'):
                    devvm.start(vm)
                self.assertTrue((vm.run / 'boot.lock').is_dir())
                devvm.stop(vm)
                self.assertEqual(child.wait(timeout=5), -signal.SIGTERM)
            finally:
                if child.poll() is None:
                    child.terminate()

    def test_a_banner_is_not_a_pinned_login(self):
        vm = self.vm
        with patch.object(devvm, 'ssh_answers', return_value=True), \
                patch.object(vm, 'processes', return_value=[]), \
                patch.object(vm, 'qemu', side_effect=[None, os.getpid(), os.getpid()]), \
                patch.object(vm, 'guest', return_value=subprocess.CompletedProcess([], 255)), \
                patch.object(devvm.subprocess, 'Popen'), patch.object(devvm.os, 'setpriority') as priority, \
                self.assertRaisesRegex(ValueError, 'SSH'):
            devvm.start(vm)
        priority.assert_not_called()
        self.assertFalse(vm.qemu_pid.exists())

    def test_build_signal_removes_private_staging(self):
        def write_account(command, **options):
            Path(command[-1]).write_text('private')

        for number in (signal.SIGTERM, signal.SIGHUP):
            self.addCleanup(signal.signal, number, signal.getsignal(number))

        for number in (signal.SIGTERM, signal.SIGHUP):
            with self.subTest(signal=number), tempfile.TemporaryDirectory() as directory:
                vm = devvm.DevVm(directory)
                with patch.dict(os.environ, TEST_SIGNAL=str(int(number))), \
                        patch.object(devvm.vm_site, 'load_site'), \
                        patch.object(devvm.devvm_share, 'load', return_value=None), \
                        patch.object(devvm.toolchain, 'require_e2fsprogs', return_value=['debugfs']), \
                        patch.object(devvm.toolchain, 'verify_version'), \
                        patch.object(devvm.subprocess, 'run', side_effect=write_account):
                    with self.assertRaises(SystemExit):
                        devvm.build(vm, Path('unused'))
                self.assertFalse((vm.base / 'building').exists())
                self.assertFalse(list(vm.base.glob('building-*')))
                self.assertFalse(list(vm.base.glob('account-*')))

    def test_failed_connection_publication_restores_the_run_and_pin(self):
        vm = self.vm
        vm.write_connection('fixture', 'ssh-ed25519 old')
        home = vm.run / 'home.img'
        home.write_bytes(b'work')
        scratch = vm.base / 'scratch'
        staging = scratch / 'run'
        staging.mkdir(parents=True)
        (staging / 'home.img').hardlink_to(home)
        (scratch / 'known_hosts').write_text('new')
        # Missing staged config fails after the run and pin have moved.
        with self.assertRaises(FileNotFoundError):
            devvm.publish(vm, scratch, staging, True)
        self.assertEqual(home.read_bytes(), b'work')
        self.assertTrue(home.samefile(staging / 'home.img'))
        self.assertIn('ssh-ed25519 old', vm.known_hosts.read_text())
        vm.require_built()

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
                patch.object(self.vm, 'launchers', return_value=set()), \
                patch.object(self.vm, 'guest', return_value=subprocess.CompletedProcess([], sync_status)) as guest, \
                patch.object(devvm.subprocess, 'run') as run:
            try:
                devvm.stop(self.vm, **options)
            finally:
                self.commands = [call.args[0] for call in run.call_args_list]
                self.synced = guest.called

    def test_stop_allows_an_immediate_restart_or_upgrade(self):
        vm = self.vm
        for queued in (False, True):
            # The supervisor outlives the worker's boot.lock until the next poll.
            live = {123}
            vm.launcher_pid.write_text('123\n')
            if queued:
                vm.queued.touch()
            with self.subTest(queued=queued), \
                    patch.object(vm, 'qemu', side_effect=[None if queued else 456, None]), \
                    patch.object(vm, 'launchers', return_value=live), \
                    patch.object(devvm.subprocess, 'run'), patch.object(devvm.os, 'kill'), \
                    patch.object(devvm.time, 'sleep', side_effect=lambda delay: live.clear()):
                devvm.stop(vm, force=True)
                vm.require_stopped()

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
        # kernel/src/fs/vfs/boot.rs refuses a writable /home to a desktop target.
        self.assertEqual(devvm.boot_intent({'breenfs-system': system, 'breenfs-home': home}).decode().splitlines(),
                         ['BREENIX-BOOT 3', 'target persistent', f'mount {system} / rw', f'mount {home} /home rw'])

    def test_bdev_runs_the_btest_that_userland_syncs_refresh(self):
        hosts = self.vm.base / 'hosts/arm64-dev.json'
        devvm.write_host_config(self.vm, 'dev', hosts)
        written = json.loads(hosts.read_text())
        self.assertEqual(written['btest_path'], '/usr/bin/btest')
        # A configuration from before this change names the copy kept in /home.
        hosts.write_text(json.dumps({**written, 'btest_path': '/home/dev/bin/btest', 'jump': 'bastion'}))
        devvm.write_host_config(self.vm, 'dev', hosts)
        self.assertEqual(json.loads(hosts.read_text()), {**written, 'jump': 'bastion'})
        # Any other runner was chosen by hand.
        chosen = json.dumps({**written, 'btest_path': '/home/dev/trial/btest'})
        hosts.write_text(chosen)
        devvm.write_host_config(self.vm, 'dev', hosts)
        self.assertEqual(hosts.read_text(), chosen)

    def test_the_operator_password_is_reset_to_the_install_lock_once(self):
        ran = []
        with patch.object(self.vm, 'guest', side_effect=lambda command, **_: ran.append(command)
                          or subprocess.CompletedProcess([], 0)):
            devvm.reset_operator_once(self.vm, 'dev', '1000')
            devvm.reset_operator_once(self.vm, 'dev', '1000')
        # passwd -d then -l leaves exactly `!`, which brings the login screen's first-boot form.
        self.assertEqual(ran, ['sudo -n /usr/bin/passwd -d dev', 'sudo -n /usr/bin/passwd -l dev'])
        self.assertTrue((self.vm.base / devvm.OPERATOR_RESET).exists())

    def test_a_failed_reset_is_tried_again(self):
        with patch.object(self.vm, 'guest', side_effect=subprocess.CalledProcessError(1, 'passwd')), \
                self.assertRaises(subprocess.CalledProcessError):
            devvm.reset_operator_once(self.vm, 'dev', '1000')
        self.assertFalse((self.vm.base / devvm.OPERATOR_RESET).exists())

    def test_an_operator_who_is_not_the_box_account_keeps_its_password(self):
        # The first-boot form serves only uid 1000, so `!` elsewhere would lock the operator out.
        with patch.object(self.vm, 'guest') as guest:
            devvm.reset_operator_once(self.vm, 'dev', '1001')
        guest.assert_not_called()
        self.assertFalse((self.vm.base / devvm.OPERATOR_RESET).exists())

    def test_build_never_replaces_an_existing_vm(self):
        (self.vm.run / 'home.img').write_bytes(b'work')
        with patch.object(devvm.subprocess, 'run') as run, self.assertRaisesRegex(ValueError, 'not rebuilt in place'):
            devvm.build(self.vm, Path('unused'))
        run.assert_not_called()
        self.assertEqual((self.vm.run / 'home.img').read_bytes(), b'work')


if __name__ == '__main__':
    unittest.main()
