"""Host checks for the development VM wrapper; no VM is started."""
import io
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import unittest
import uuid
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
        self.screen = self.enterContext(patch.object(devvm.mac_screen, 'window_resolution', return_value=None))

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

    def test_the_window_fills_the_screen_unless_a_size_is_named(self):
        def launched(**options):
            with patch.object(self.vm, 'processes', return_value=[]), \
                    patch.object(devvm.subprocess, 'Popen', side_effect=OSError('at launch')) as popen, \
                    self.assertRaisesRegex(OSError, 'at launch'):
                devvm.start(self.vm, **options)
            command = popen.call_args.args[0]
            return command[command.index('--resolution') + 1] if '--resolution' in command else None

        self.assertIsNone(launched())  # A screen that cannot be read leaves the guest its own size.
        self.screen.return_value = '3456x2050@2'
        self.assertEqual(launched(), '3456x2050@2')
        self.assertEqual(launched(resolution='2560x1600'), '2560x1600')
        self.assertIsNone(launched(display=False))

    def test_only_the_default_vm_is_called_breenix_and_shares_the_clipboard(self):
        def launched(**options):
            with patch.object(self.vm, 'processes', return_value=[]), \
                    patch.object(devvm.subprocess, 'Popen', side_effect=OSError('at launch')) as popen, \
                    self.assertRaisesRegex(OSError, 'at launch'):
                devvm.start(self.vm, **options)
            command = popen.call_args.args[0]
            return command[command.index('--title') + 1] if '--title' in command else None, '--share-clipboard' in command

        title, shares = launched()
        self.assertRegex(title, r'^Test: VM [\w.-]+$')
        self.assertFalse(shares)
        with patch.object(devvm, 'default_base', return_value=self.vm.base):
            self.assertEqual(launched(), ('Breenix', True))
            self.assertEqual(launched(display=False), (None, False))

    def test_a_resolution_has_a_pixel_for_each_of_the_screens(self):
        self.assertEqual(devvm.mac_screen.resolution(2056, 1258, 2), '4112x2516@2')
        self.assertEqual(devvm.mac_screen.resolution(1920.0, 1023.0, 1.0), '1920x1023@1')
        self.assertIsNone(devvm.mac_screen.resolution(1920, 1023, 1.5))
        self.assertIsNone(devvm.mac_screen.resolution(0, 0, 2))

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
                patch.object(devvm.subprocess, 'Popen'), \
                self.assertRaisesRegex(ValueError, 'SSH'):
            devvm.start(vm)
        self.assertFalse(vm.qemu_pid.exists())

    def test_build_signal_removes_private_staging(self):
        def write_account(command, **options):
            if 'operator-account' in command:
                Path(command[-1]).write_text('private')

        for number in (signal.SIGTERM, signal.SIGHUP):
            self.addCleanup(signal.signal, number, signal.getsignal(number))

        for number in (signal.SIGTERM, signal.SIGHUP):
            with self.subTest(signal=number), tempfile.TemporaryDirectory() as directory:
                vm = devvm.DevVm(directory)
                with patch.dict(os.environ, TEST_SIGNAL=str(int(number)), BREENIX_VM_SITE='visitor-site'), \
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
        # bdm restarts last, so the form it shows is the reset account's.
        self.assertEqual(ran, ['sudo -n /usr/bin/passwd -d dev', 'sudo -n /usr/bin/passwd -l dev',
                               f"sudo -n /bin/sh -c '{devvm.RESTART_LOGIN}'"])
        self.assertTrue((self.vm.base / devvm.OPERATOR_RESET).exists())

    def test_a_failed_restart_does_not_reset_the_password_again(self):
        ran = []
        with patch.object(self.vm, 'guest', side_effect=lambda command, **_: ran.append(command)
                          or subprocess.CompletedProcess([], int('/bin/sh' in command))):
            devvm.reset_operator_once(self.vm, 'dev', '1000')
            devvm.reset_operator_once(self.vm, 'dev', '1000')
        self.assertEqual(len(ran), 3)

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

    def test_others_reach_gus_kit_unless_it_is_turned_off(self):
        for words, port in (([], 7890), (['--collab-host'], 7890), (['--collab-host', '17890'], 17890),
                            (['--no-collab-host'], None)):
            with self.subTest(words=words), patch.object(devvm, 'start') as start, \
                    patch.object(devvm.sys, 'argv', ['devvm.py', 'start', *words]):
                self.assertEqual(devvm.main(), 0)
            self.assertEqual((start.call_args.args[2], start.call_args.args[4]), (port, bool(words)))

    def test_the_collaboration_forward_is_checked_passed_and_shown(self):
        vm = self.vm
        with self.assertRaisesRegex(ValueError, 'port from 1'):
            devvm.start(vm, collab_port=65536)
        with socket.socket() as listener:
            listener.bind(('0.0.0.0', 0))
            listener.listen()
            with self.assertRaisesRegex(ValueError, 'cannot be bound.*--no-collab-host'):
                devvm.start(vm, collab_port=listener.getsockname()[1])
            # A port that nobody asked for keeps no VM from starting.
            for port in (listener.getsockname()[1], vm.port):
                launcher = devvm.subprocess.CompletedProcess([], 0)
                launcher.pid = 123
                with self.subTest(taken=port), patch.object(vm, 'processes', return_value=[]), \
                        patch.object(devvm.subprocess, 'Popen', return_value=launcher) as launch, \
                        patch.object(devvm, 'ssh_answers', return_value=True), patch.object(vm, 'qemu', return_value=456), \
                        patch.object(vm, 'require_stopped'), patch.object(vm, 'guest', return_value=launcher), \
                        patch.object(devvm, 'digest', return_value=''), patch.object(devvm, 'status'), \
                        patch('sys.stderr', new_callable=io.StringIO) as said:
                    devvm.start(vm, collab_port=port, collab_asked=False)
                self.assertNotIn('--collab-port', launch.call_args.args[0])
                self.assertRegex(said.getvalue(), f'nobody can join .*port {port} .*--collab-host PORT')
                vm.queued.unlink()
        with self.assertRaisesRegex(ValueError, 'is the SSH port'):
            devvm.start(vm, collab_port=vm.port)
        self.assertFalse(vm.queued.exists())
        with socket.socket() as probe:
            probe.bind(('0.0.0.0', 0))
            port = probe.getsockname()[1]
        with patch.object(vm, 'processes', return_value=[]), \
                patch.object(devvm.subprocess, 'Popen', side_effect=OSError('launched')) as launch, \
                self.assertRaisesRegex(OSError, 'launched'):
            devvm.start(vm, collab_port=port)
        command = launch.call_args.args[0]
        self.assertEqual(command[command.index('--collab-port') + 1], str(port))
        qemu = (f'qemu-system-aarch64 -qmp unix:{vm.run}/qmp.sock,server=on,wait=off -netdev '
                'user,id=net0,hostfwd=tcp:127.0.0.1:2345-:22')
        for forward, shown in (('', 'collaboration: off'),
                               (f',hostfwd=tcp:0.0.0.0:{port}-:7890', f'collaboration: 0.0.0.0:{port} -> guest 7890')):
            with self.subTest(forward=forward), patch.object(vm, 'processes', return_value=[(123, qemu + forward)]), \
                    patch.object(devvm.os, 'getpriority', return_value=15), \
                    patch('sys.stdout', new_callable=io.StringIO) as output:
                self.assertTrue(devvm.status(vm))
            self.assertIn(shown, output.getvalue())

    def test_an_update_from_another_mac_replaces_the_system_and_keeps_home(self):
        vm, home = self.vm, self.vm.base / 'other-mac'
        target = home / devvm.TARGET / 'aarch64'
        home.mkdir()
        bundles = []
        for name, dest in (('QEMU-GL.app', 'Library/Caches/breenix/qemu-gl/pin/QEMU-GL.app'),
                           ('qemu-ui-0123', 'Library/Caches/breenix/qemu-ui-0123')):
            (vm.base / 'host' / name).mkdir(parents=True)
            (vm.base / 'host' / name / 'payload').write_text(name)
            bundles.append((vm.base / 'host' / name, dest))
        # The working tree's scripts, which receive runs from on the other side.
        archive = ('commit', ['tar', '-cf', '-', '-C', devvm.ROOT, '--exclude=__pycache__', 'scripts'])
        volumes = {'breenfs-system': str(uuid.uuid4()), 'breenfs-home': str(uuid.uuid4())}
        (vm.base / devvm.SITE_RECORD).write_text(f'{vm.base / "visitor-site"}\n')

        def send(system, key, home_volume):
            (vm.run / 'system.img').write_text(system)
            (vm.run / 'boot-intent').write_bytes(devvm.boot_intent({**volumes, 'breenfs-home': home_volume}))
            vm.write_connection('visitor', f'ssh-ed25519 {key}')
            with patch.object(devvm, 'tools_archive', return_value=archive), \
                    patch.object(devvm, 'qemu_bundles', return_value=bundles):
                devvm.send(vm, home=home)

        (vm.run / 'home.img').write_text('empty home')
        send('system 1', 'AAAAone', volumes['breenfs-home'])
        self.assertEqual((target / 'vm/home.img').read_text(), 'empty home')
        (target / 'vm/home.img').write_text('drawings')
        send('system 2', 'AAAAtwo', volumes['breenfs-home'])
        self.assertEqual((target / 'vm/system.img').read_text(), 'system 2')
        self.assertEqual((target / 'vm/home.img').read_text(), 'drawings')
        resolved = subprocess.run(['/usr/bin/ssh', '-G', '-F', target / 'ssh_config', devvm.ALIAS], check=True,
                                  capture_output=True, text=True).stdout
        self.assertIn(f'userknownhostsfile {target / "known_hosts"}\n', resolved)
        self.assertIn('AAAAtwo', (target / 'known_hosts').read_text())
        self.assertTrue((home / devvm.TARGET / 'breenix/scripts/devvm.sh').exists())
        self.assertFalse((home / devvm.TARGET / 'incoming').exists())
        for source, dest in bundles:
            self.assertEqual((home / dest / 'payload').read_text(), source.name)
        # A system built for another home volume would not mount this one, so it is refused before
        # any of it, or the scripts, reach the other Mac.
        with self.assertRaisesRegex(ValueError, 'another home volume.*nothing was copied'):
            send('system 3', 'AAAAthree', str(uuid.uuid4()))
        self.assertEqual(sorted(p.name for p in (home / devvm.TARGET / 'incoming').rglob('*')), ['aarch64', 'breenix'])
        self.assertEqual((target / 'vm/system.img').read_text(), 'system 2')
        self.assertEqual((target / 'vm/home.img').read_text(), 'drawings')

    def test_only_a_vm_built_from_another_logins_site_is_sent(self):
        vm, home = self.vm, self.vm.base / 'other-mac'
        home.mkdir()
        record = vm.base / devvm.SITE_RECORD
        record.write_text(f'{vm.base / "visitor-site"}\n')
        cases = (
            # No BREENIX_DEVVM_DIR: send refuses the default VM, the operator's own.
            ('default VM', lambda: patch.object(devvm, 'default_base', return_value=vm.base), 'never sent'),
            # A VM in its own directory built from the operator's own site file carries that login.
            ('default site', lambda: patch.object(devvm.vm_site, 'default_path',
                                                  return_value=vm.base / 'visitor-site'), 'your own site file'),
        )
        for name, context, refusal in cases:
            with self.subTest(name), context(), patch.object(devvm, 'qemu_bundles') as bundles, \
                    self.assertRaisesRegex(ValueError, refusal):
                devvm.send(vm, home=home)
            bundles.assert_not_called()
        record.unlink()
        with self.assertRaisesRegex(ValueError, 'does not record'):
            devvm.send(vm, home=home)
        self.assertEqual(list(home.iterdir()), [])

    def test_a_vm_for_another_login_builds_and_upgrades_only_from_its_named_site(self):
        vm, site = self.vm, self.vm.base / 'visitor-site'
        environment = {name: value for name, value in os.environ.items() if name != 'BREENIX_VM_SITE'}
        with patch.dict(os.environ, environment, clear=True), patch.object(devvm, 'assemble') as assemble:
            # BREENIX_DEVVM_DIR without BREENIX_VM_SITE would otherwise read the operator's site.
            shutil.rmtree(vm.run)
            with self.assertRaisesRegex(ValueError, 'set BREENIX_VM_SITE'):
                devvm.build(vm, Path('unused'))
            self.assertFalse((vm.base / devvm.SITE_RECORD).exists())
            os.environ['BREENIX_VM_SITE'] = str(site)
            assemble.side_effect = lambda *args, **options: (vm.run.mkdir(), {})[1]
            devvm.build(vm, Path('unused'))
            self.assertEqual(assemble.call_args.kwargs['path'], site)
            self.assertEqual((vm.base / devvm.SITE_RECORD).read_text(), f'{site}\n')
            assemble.reset_mock()
            for named, refusal in ((None, 'set BREENIX_VM_SITE'), (vm.base / 'other-site', 'was built from')):
                with self.subTest(named=named), patch.dict(os.environ):
                    os.environ.pop('BREENIX_VM_SITE')
                    if named:
                        os.environ['BREENIX_VM_SITE'] = str(named)
                    with self.assertRaisesRegex(ValueError, refusal):
                        devvm.upgrade(vm, 'HEAD')
            assemble.assert_not_called()

    def test_an_upgrade_carries_the_operators_password_entry(self):
        """The old disk's entry, made up here, reaches the new disk whole, and no message shows it."""
        environment, base = devvm.build_environment(), self.vm.base
        tools = devvm.ROOT / 'tools/breenfs'
        subprocess.run(['cargo', 'build', '--quiet', '--release', '--locked', '--manifest-path', tools / 'Cargo.toml',
                        '--bin', 'breenfs-mkfs'], check=True, env=environment)

        def old_disk(name, **files):
            """A BreenFS image with these lines in /etc/shadow and the staged file."""
            tree, image = base / name, base / f'{name}.img'
            for part, where in (('live', 'etc'), ('staged', '.breenix-shared/etc')):
                (tree / where).mkdir(parents=True)
                if part in files:
                    (tree / where / 'shadow').write_text(files[part])
            subprocess.run([tools / 'target/release/breenfs-mkfs', '--populate', tree, '--size', str(64 << 20), image],
                           check=True, capture_output=True)
            return image

        site, chosen = 'visitor:from-the-site:::::::', 'visitor:chosen-at-the-form:20800:0:99999:7:::'
        others = 'root:other-secret:::::::\nvisitor2:third-secret:::::::\n'
        for name, files, expected in (
                ('chosen', dict(live=others + chosen + '\n'), chosen),
                # A disk that has not booted yet holds the password there. The image's own test
                # account can have the operator's name.
                ('waiting', dict(live=others, staged=chosen + '\n'), chosen),
                ('fixture-waiting', dict(live=others + 'visitor:!:::::::\n', staged=chosen + '\n'), chosen),
                ('locked', dict(live=others + 'visitor:!:20800::::::\n'), 'visitor:!:20800::::::'),
                ('absent', dict(live=others), None)):
            with self.subTest(name):
                self.assertEqual(devvm.password_entry(old_disk(name, **files), 'visitor', environment), expected)
        for name, lines in (('short', 'visitor:short-secret:::\n'), ('twice', 2 * (chosen + '\n'))):
            with self.subTest(name), self.assertRaises(ValueError) as refused:
                devvm.password_entry(old_disk(name, live=others + lines), 'visitor', environment)
            self.assertNotRegex(str(refused.exception), 'secret|chosen')
        (base / 'broken.img').write_bytes(bytes(1 << 20))
        with self.assertRaisesRegex(ValueError, 'cannot read'):
            devvm.password_entry(base / 'broken.img', 'visitor', environment)

        new, tree = base / 'new.img', base / 'new'
        (tree / '.breenix-shared/etc').mkdir(parents=True)
        (tree / '.breenix-shared/etc/shadow').write_text(site + '\n')
        mke2fs, = devvm.toolchain.require_e2fsprogs('mke2fs')
        subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', tree, new, '4M'], check=True, capture_output=True)
        before = set(base.iterdir())
        devvm.stage_password(new, chosen)
        self.assertEqual(devvm.debugfs(new, f'cat {devvm.STAGED_SHADOW}'), chosen + '\n')
        self.assertRegex(devvm.debugfs(new, f'stat {devvm.STAGED_SHADOW}'), r'Mode:  0600[^$]*User: +0 +Group: +0 ')
        self.assertEqual(set(base.iterdir()), before)

    def test_only_an_upgrade_takes_the_password_of_the_old_disk(self):
        for commit, expected in (('c' * 40, 'visitor:chosen:::::::'), (None, None)):
            with self.subTest(commit=commit), \
                    patch.object(devvm.vm_site, 'load_site', return_value={'OPERATOR_USER': 'visitor'}), \
                    patch.object(devvm.devvm_share, 'load', return_value=None), \
                    patch.object(devvm.toolchain, 'verify_version'), patch.object(devvm.signal, 'signal'), \
                    patch.object(devvm.os, 'setpriority'), \
                    patch.object(devvm, 'password_entry', return_value='visitor:chosen:::::::') as entry, \
                    patch.object(devvm.subprocess, 'check_output', return_value='c' * 40), \
                    patch.object(devvm.subprocess, 'run', side_effect=lambda command, **_: (
                        Path(command[-1]).write_text('') if 'operator-account' in command else None)), \
                    patch.object(devvm.subprocess, 'Popen') as builder, \
                    patch.object(devvm.json, 'loads', return_value={'commit': commit}), \
                    patch.object(devvm.Path, 'read_text', return_value=''), \
                    patch.object(devvm, 'finish_build', side_effect=InterruptedError) as finish:
                builder.return_value.__enter__.return_value.wait.return_value = 0
                with self.assertRaises(InterruptedError):
                    devvm.assemble(self.vm, Path('unused'), commit)
                self.assertEqual(finish.call_args.args[-1], expected)
                self.assertEqual(entry.called, commit is not None)

    def test_a_kernel_swap_leaves_the_disks_and_their_commit(self):
        with tempfile.TemporaryDirectory() as temporary:
            built = Path(temporary) / 'target/aarch64-breenix-kernel/release/kernel-aarch64'
            built.parent.mkdir(parents=True)
            built.write_text('new')
            for name in ('kernel', 'system.img', 'source-commit'):
                (self.vm.run / name).write_text('old')
            with patch.object(devvm, 'ROOT', Path(temporary)), patch.object(devvm.subprocess, 'run') as cargo, \
                    patch.object(devvm, 'programs_reach'), patch('sys.stdout', io.StringIO()):
                devvm.kernel(self.vm)
            self.assertEqual(cargo.call_count, 1)
            found = {path.name: path.read_text() for path in self.vm.run.iterdir() if path.stat().st_size}
        self.assertEqual(found, {'kernel': 'new', 'kernel.previous': 'old', 'system.img': 'old', 'source-commit': 'old'})

    def test_kernels_that_do_not_boot_never_replace_the_last_one_that_did(self):
        vm = self.vm
        kernel, previous = vm.run / 'kernel', vm.run / 'kernel.previous'
        kernel.write_text('first')

        def swap(text):
            with tempfile.TemporaryDirectory() as temporary:
                built = Path(temporary) / 'target/aarch64-breenix-kernel/release/kernel-aarch64'
                built.parent.mkdir(parents=True)
                built.write_text(text)
                with patch.object(devvm, 'ROOT', Path(temporary)), patch.object(devvm.subprocess, 'run'), \
                        patch.object(devvm, 'programs_reach'), patch('sys.stdout', io.StringIO()):
                    devvm.kernel(vm)

        def start(login):
            # The launcher copies kernel to boot-kernel before QEMU runs (vm-artifacts.py verify).
            launch = lambda *_, **__: shutil.copyfile(kernel, vm.run / 'boot-kernel') and unittest.mock.Mock(pid=1)
            with patch.object(devvm, 'ssh_answers', return_value=True), patch.object(devvm, 'status'), \
                    patch.object(vm, 'processes', return_value=[]), \
                    patch.object(vm, 'qemu', side_effect=[None, 123]), \
                    patch.object(vm, 'guest', return_value=subprocess.CompletedProcess([], login)), \
                    patch.object(devvm.subprocess, 'Popen', side_effect=launch):
                devvm.start(vm)

        start(0)
        for broken in ('second', 'third'):
            swap(broken)
            self.assertEqual((kernel.read_text(), previous.read_text()), (broken, 'first'))
            with self.assertRaisesRegex(ValueError, 'SSH'):
                start(255)
        swap('fourth')
        self.assertEqual(previous.read_text(), 'first')
        start(0)
        swap('fifth')
        self.assertEqual(previous.read_text(), 'fourth')

    def test_build_never_replaces_an_existing_vm(self):
        (self.vm.run / 'home.img').write_bytes(b'work')
        with patch.object(devvm.subprocess, 'run') as run, self.assertRaisesRegex(ValueError, 'not rebuilt in place'):
            devvm.build(self.vm, Path('unused'))
        run.assert_not_called()
        self.assertEqual((self.vm.run / 'home.img').read_bytes(), b'work')

    def test_build_takes_the_wonderland_it_is_given(self):
        words = ['devvm.py', 'build', '--toolchain', '/unused', '--wonderland', 'topic']
        with patch.object(devvm, 'build') as build, patch.object(devvm.sys, 'argv', words):
            devvm.main()
        self.assertEqual(build.call_args.args[1:], (Path('/unused'), 'topic', None, None))

    def provisioned(self, program):
        """Provision a stand-in for the machine whose compiler makes `program`; give what it then selects.

        Its disk selects an older toolchain, and its /lib is not looked at."""
        name = 'aarch64-11111111-22222222'
        machine = self.vm.base / 'machine'
        toolchains, lib = machine / 'rust', machine / 'lib'
        lib.mkdir(parents=True)
        selection = lib / 'rust-current'
        selection.write_text('aarch64-00000000-00000000\n')
        run = subprocess.run

        def bsync(command, **options):
            compiler = toolchains / name / 'bin/rustc'
            compiler.parent.mkdir(parents=True)
            compiler.write_text(f"#!/bin/sh\ngrep -q 'fn main' proof.rs || exit 1\n"
                                f"echo {shlex.quote(program)} > proof\nchmod 755 proof\n")
            compiler.chmod(0o755)

        def guest(command, **options):
            if 'rustc' not in command and 'rust-current.new' not in command:
                return subprocess.CompletedProcess(command, 0, '', '')
            for path, stand_in in ((devvm.TOOLCHAINS, toolchains), ('/usr/lib/breenix', lib),
                                   ('/bin/mktemp', '/usr/bin/mktemp'), ('sudo -n ', '')):
                command = command.replace(path, str(stand_in))
            return run(['/bin/sh', '-c', command], env={'HOME': str(machine), 'PATH': '/usr/bin:/bin'}, **options)

        site = {'OPERATOR_USER': 'fixture', 'OPERATOR_UID': '1000'}
        try:
            with patch.object(self.vm, 'guest', side_effect=guest), \
                    patch.object(devvm.subprocess, 'run', side_effect=bsync), \
                    patch.object(devvm.toolchain, 'verify_version'), \
                    patch.object(devvm.vm_site, 'load_site', return_value=site), \
                    patch.object(devvm.devvm_share, 'provision'), \
                    patch.object(devvm, 'reset_operator_once'):
                devvm.provision(self.vm, self.vm.base / name)
        finally:
            self.assertEqual(sorted(path.name for path in machine.iterdir()), ['lib', 'rust'])  # No proof is left.
            self.selected = selection.read_text().strip()
        self.assertEqual(self.selected, name)
        self.assertEqual((self.vm.run / 'toolchain-path').read_text(), f'{self.vm.base / name}\n')

    def test_provision_selects_a_toolchain_that_works_there(self):
        self.provisioned('echo "$@"')

    def test_provision_leaves_the_selection_when_the_toolchain_does_not_work(self):
        with self.assertRaisesRegex(ValueError, 'not selected.*exit 127.*no such library'):
            self.provisioned('echo no such library >&2; exit 127')
        self.assertEqual(self.selected, 'aarch64-00000000-00000000')
        self.assertFalse((self.vm.run / 'toolchain-path').exists())


if __name__ == '__main__':
    unittest.main()
