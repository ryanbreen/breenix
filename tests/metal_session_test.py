"""Console-session lifecycle rules, with synthetic input and management state."""
import hashlib
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import metal_tools_test as existing

boot, m, machine = existing.boot, existing.m, existing.machine


class SessionTest(existing.StateTest):
    def setUp(self):
        super().setUp()
        self.args = SimpleNamespace(id='20261017T000009Z-metal', mode='console', payload='image',
                                    session=True, idle_minutes=2, input=None, disk=None,
                                    target='branch:fixture', task='', commit='a' * 40, inject=None, nmi=False)
        with patch.object(m, 'load_site', return_value={}):
            self.driver = boot.Driver(self.args)
        self.driver.event, self.driver.phase = Mock(), Mock()
        self.driver.dir.mkdir(parents=True)
        self.driver.t0 = 100

    def test_four_hour_ceiling_is_written_from_observed_power_on_and_expires_at_boundary(self):
        d = self.driver
        with patch.object(m, 'rf', return_value={'startedAt': 102}), \
             patch.object(m, 'rf_get', return_value={'Boot': {'BootSourceOverrideEnabled': 'Once',
                                                            'BootSourceOverrideTarget': 'UefiHttp'}}), \
             patch.object(m, 'update_lease') as update, patch.object(m, 'now', return_value=100):
            d.power_on()
        self.assertEqual(d.lease_ceiling, 102 + 4 * 3600)
        self.assertEqual(update.call_args.kwargs['ceilingAt'], d.lease_ceiling)
        d.kernel_started = d.complete_at = d.request_at = 110
        d.on_line('[console] input clock alive', observed_at=d.lease_ceiling - 2)
        with patch.object(m, 'now', return_value=d.lease_ceiling - 1):
            d.check_deadlines()  # Neither output silence nor the usual console deadline applies.
        with patch.object(m, 'now', return_value=d.lease_ceiling):
            with self.assertRaises(boot.Finish) as result:
                d.check_deadlines()
        self.assertEqual(result.exception.status, m.EXIT_DONE)
        self.assertFalse(result.exception.hung)

    def test_quiet_session_needs_live_input_clock_even_when_other_output_continues(self):
        d = self.driver
        d.kernel_started = d.complete_at = d.request_at = 110
        d.last_serial = 500
        with patch.object(m, 'now', return_value=231):
            with self.assertRaises(boot.Finish) as result:
                d.check_deadlines()
        self.assertEqual(result.exception.status, m.EXIT_HUNG)
        self.assertTrue(result.exception.hung)
        d.on_line('Breenix login: unfinished-input[console] input clock alive', observed_at=231)
        with patch.object(m, 'now', return_value=351):
            d.check_deadlines()
        with patch.object(m, 'now', return_value=352):
            with self.assertRaises(boot.Finish) as result:
                d.check_deadlines()
        self.assertEqual(result.exception.status, m.EXIT_HUNG)

    def test_power_off_observation_ends_session_without_waiting_for_idle_or_ceiling(self):
        d = self.driver
        for reading in [{'t': 119, 'power': 'Off'}, {'t': 120, 'error': 'unavailable'},
                        {'t': 121, 'power': 'On'}]:
            d.bmc_events = [reading]
            d.pump_bmc()
        d.bmc_events = [{'t': 122, 'power': 'Off'}]
        with self.assertRaises(boot.Finish) as result:
            d.pump_bmc()
        self.assertEqual(result.exception.status, m.EXIT_DONE)
        self.assertFalse(result.exception.hung)

    def test_only_exact_kernel_idle_line_ends_a_session_and_driver_never_types(self):
        d = self.driver
        d.kernel_started = 110
        d.final_marker = ('ordinary completion', 'line')
        d.final_seen = True
        d.console_done = True
        d.console_send = Mock()
        for text in ['Breenix login: ', 'Password: ', 'ordinary completion',
                     '[console] input idle 30 min', 'echo [console] input idle 2 min']:
            d.on_line(text)
        d.console_send.assert_not_called()
        with self.assertRaises(boot.Finish) as result:
            d.on_line('[console] input idle 2 min')
        self.assertEqual(result.exception.status, m.EXIT_DONE)
        self.assertIn('input idle', result.exception.reason)

    def test_stop_interrupts_session_and_uses_immediate_power_off_without_nmi(self):
        d = self.driver
        (d.dir / 'stop-request').touch()
        with self.assertRaises(boot.Finish) as result:
            d.checkpoint()
        self.assertEqual(result.exception.status, m.EXIT_STOPPED)
        with patch.object(m, 'force_off_and_wait', return_value=True) as off, patch.object(m, 'rf') as rf:
            self.assertTrue(d.power_off(result.exception.hung))
        off.assert_called_once()
        rf.assert_not_called()
        d.t0 = None
        with self.assertRaises(boot.Finish) as result:
            d.checkpoint()
        self.assertEqual(result.exception.status, m.EXIT_CANCELLED)

    def test_reaper_keeps_session_past_normal_ceiling_then_powers_off_at_session_ceiling(self):
        d = self.driver
        ceiling = 100 + boot.ceiling_seconds(self.args)
        lease = {'id': d.id, 'kind': 'console-session', 'state': 'powered',
                 'heartbeat': 2000, 'ceilingAt': ceiling}
        m.write_json(m.STATE / m.LEASE, lease)
        reaper = machine.Machine({})
        with patch.object(m, 'now', return_value=2000), patch.object(m, 'holder_alive', return_value=True), \
             patch.object(m, 'force_off_and_wait') as off:
            reaper.reap()
        off.assert_not_called()
        lease['heartbeat'] = ceiling
        m.write_json(m.STATE / m.LEASE, lease)
        with patch.object(m, 'now', return_value=ceiling), patch.object(m, 'holder_alive', return_value=True), \
             patch.object(m, 'force_off_and_wait', return_value=True) as off, \
             patch.object(machine, 'end_session_side_effects'):
            reaper.reap()
        off.assert_called_once()
        self.assertEqual((d.dir / 'exit-status').read_text(), '0\n')
        self.assertIsNone(m.read_lease())

    def test_operator_record_cannot_be_scored_even_without_a_definition(self):
        d = self.driver
        d.dir.rmdir()
        d.create_record()
        record = m.read_json(d.dir / 'run.json')
        self.assertEqual(record['kind'], 'console-session')
        self.assertFalse(record['evidenceEligible'])
        with self.assertRaisesRegex(ValueError, 'never scored'):
            boot.metal_score.score(d.dir)
        d.load_definition()
        self.assertIsNone(d.final_marker)
        self.assertEqual(d.required_stages, [])

    def test_session_options_reject_automated_typing_install_and_bad_idle_before_host_access(self):
        runner = existing.load_script('metal-run')
        for changes in [dict(mode='shell'), dict(input='sol'), dict(disk='install'),
                        dict(idle_minutes=-1), dict(idle_minutes=0), dict(idle_minutes=241)]:
            args = SimpleNamespace(**(vars(self.args) | dict(suite=None) | changes))
            with self.assertRaises(SystemExit), patch.object(runner, 'host_env') as host:
                runner.boot(args)
            host.assert_not_called()

    def test_host_runner_forwards_session_and_idle_without_automated_input(self):
        runner = existing.load_script('metal-run')
        args = SimpleNamespace(**(vars(self.args) | dict(sha=None, branch='fixture', suite=None,
                               no_wait=False, serve_as=None, content_type=None, ramdisk=True)))
        env = {'METAL_INSTANCE': 'fixture'}
        with patch.object(runner, 'host_env', return_value=env), \
             patch.object(runner, 'resolve', return_value='a' * 40), \
             patch.object(runner, 'in_metal', return_value=SimpleNamespace(returncode=0, stdout='claimed', stderr='')) as send, \
             patch.object(runner.subprocess, 'Popen'), patch.object(runner.Path, 'home', return_value=m.STATE):
            self.assertEqual(runner.boot(args), 0)
        command = send.call_args.args
        self.assertIn('--session', command)
        self.assertEqual(command[command.index('--idle-minutes') + 1], '2')
        self.assertNotIn('--input', command)
        self.assertEqual(command[command.index('--disk') + 1], 'root')

    def test_stock_live_linux_is_held_until_power_off_or_the_ceiling(self):
        d = self.driver
        self.args.payload, self.args.mode, self.args.session = 'linux-live', 'default', False
        self.assertEqual(boot.ceiling_seconds(self.args), boot.SESSION_CEILING_SECONDS)
        d.lease_ceiling = 100 + boot.SESSION_CEILING_SECONDS
        d.request_at = d.complete_at = 110
        d.on_line('metal-stub: started', observed_at=112)
        self.assertIsNone(d.kernel_started)
        with patch.object(m, 'now', return_value=110 + boot.BOOTLOADER_SECONDS):
            with self.assertRaises(boot.Finish) as result:
                d.check_deadlines()  # A loader that never starts Linux still fails as a delivery.
        self.assertEqual(result.exception.status, m.EXIT_DELIVERY)
        d.on_line('[    0.000000] Linux version 6.8.0-fixture', observed_at=130)
        self.assertEqual(d.kernel_started, 130)
        with patch.object(m, 'now', return_value=d.lease_ceiling - 1):
            d.check_deadlines()  # No input clock and no output: still held.
        with patch.object(m, 'now', return_value=d.lease_ceiling):
            with self.assertRaises(boot.Finish) as result:
                d.check_deadlines()
        self.assertEqual((result.exception.status, result.exception.hung), (m.EXIT_DONE, False))
        d.bmc_events = [{'t': 140, 'power': 'Off'}]
        with self.assertRaises(boot.Finish) as result:
            d.pump_bmc()
        self.assertEqual(result.exception.status, m.EXIT_DONE)
        with self.assertRaises(boot.Finish) as result:
            d.on_line('[   12.000000] Kernel panic - not syncing: fixture', observed_at=141)
        self.assertEqual(result.exception.status, m.EXIT_SHORT)

    def test_stock_live_linux_files_must_match_their_manifest(self):
        d = self.driver
        self.args.payload, self.args.mode, self.args.session = 'linux-live', 'default', False
        inputs = d.stage / 'inputs'
        files = {}
        for name in ('stub.efi', 'esp/efi/boot/bootx64.efi', 'esp/casper/vmlinuz'):
            (inputs / name).parent.mkdir(parents=True, exist_ok=True)
            (inputs / name).write_bytes(name.encode())
            files[name] = {'size': len(name), 'sha256': hashlib.sha256(name.encode()).hexdigest()}
        (inputs / 'ready').touch()
        manifest = {'files': {**files, 'esp/casper/vmlinuz': {'size': 1, 'sha256': 'bad'}}}
        m.write_json(inputs / 'build.json', manifest)
        with patch.object(boot.metal_image, 'assemble') as assemble:
            with self.assertRaises(boot.Finish) as result:
                d.prepare_payload()
            self.assertEqual(result.exception.status, m.EXIT_CANCELLED)
            assemble.assert_not_called()
            self.assertIsNone(d.payload_facts)
            m.write_json(inputs / 'build.json', {'files': files})
            assemble.side_effect = lambda disk, esp: disk.write_bytes(b'disk')
            with patch.object(boot.metal_image, 'stub_efi', return_value={'size': 4, 'sha256': 'f' * 64}):
                d.prepare_payload()
        self.assertEqual(set(assemble.call_args.args[1]), {'efi/boot/bootx64.efi', 'casper/vmlinuz'})
        self.assertEqual((d.payload_facts['name'], d.payload_facts['sha256']), ('boot.efi', 'f' * 64))
        self.assertEqual(m.read_json(d.dir / 'linux-build.json'), {'files': files})

    def test_session_shutdown_skips_scoring(self):
        d = self.driver
        definition = d.dir / 'definition/docs/metal/boot-path.json'
        definition.parent.mkdir(parents=True)
        definition.write_text('{}')
        # Drive the real Finish handler, including power-off, with no hardware calls.
        d.create_record = Mock()
        d.claim = d.prepare_payload = d.preflight = d.do_stage = d.start_console = d.power_on = Mock()
        d.watch = Mock(side_effect=boot.Finish(m.EXIT_DONE, 'console input idle for 2 minutes'))
        d.power_off = Mock(return_value=True)
        d.cleanup = Mock()
        with patch.object(boot.metal_score, 'score') as score:
            self.assertEqual(d.run(), m.EXIT_DONE)
        d.power_off.assert_called_once_with(False)
        score.assert_not_called()
        self.assertFalse((d.dir / 'milestone-verdict.json').exists())


class LinuxLiveTest(unittest.TestCase):
    """metal-linux-live: the release's image only, with the disk drivers kept from loading."""
    def setUp(self):
        self.live = existing.load_script('metal-linux-live')
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def test_an_image_the_release_did_not_sign_for_is_refused_before_extraction(self):
        iso, sums = self.root / 'live.iso', self.root / 'SHA256SUMS'
        iso.write_bytes(b'changed')
        sums.write_text(hashlib.sha256(b'released').hexdigest() + ' *live.iso\n')
        with patch.object(self.live.subprocess, 'run') as extract, self.assertRaises(ValueError):
            self.live.prepare(iso, sums, self.root / 'out', iso, 'http://host/live.iso', 'http://host/seed/')
        extract.assert_not_called()
        self.assertFalse((self.root / 'out').exists())

    def test_the_menu_keeps_disk_drivers_out_and_takes_no_other_kernel_arguments(self):
        menu = self.live.menu('http://host:81/live.iso', 'http://host:81/seed/')
        [line] = [line for line in menu.splitlines() if line.strip().startswith('linux ')]
        [modules] = re.findall(r' module_blacklist=(\S+) ', line)
        self.assertLessEqual({'ahci', 'megaraid_sas', 'mpt3sas', 'nvme', 'usb_storage', 'uas'}, set(modules.split(',')))
        for url in ('http://host/live.iso init=/bin/sh', 'https://host/live.iso', 'http://host/a"b'):
            with self.assertRaises(ValueError):
                self.live.menu(url, 'http://host/seed/')


class TargetWriterTest(unittest.TestCase):
    def test_two_minute_console_target_survives_image_readback(self):
        import shutil
        prefix = Path('/opt/homebrew/opt/e2fsprogs/sbin')
        debugfs = shutil.which('debugfs') or str(prefix / 'debugfs')
        mke2fs = shutil.which('mke2fs') or str(prefix / 'mke2fs')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            tree = root / 'tree'
            (tree / 'etc/breenix').mkdir(parents=True)
            (tree / 'sbin').mkdir()
            (tree / 'sbin/init').write_bytes(b'\x7fELFfixture')
            image = root / 'root.img'
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', str(tree), '-F', str(image), '4096'],
                           check=True, capture_output=True)
            subprocess.run(['bash', str(existing.TOOLS.parent / 'write-boot-target.sh'), str(image), '--console'],
                           check=True, capture_output=True,
                           env=dict(os.environ, BREENIX_CONSOLE_IDLE_MINUTES='2', BREENIX_REQUIRE_DEBUGFS='1'))
            result = subprocess.run([debugfs, '-R', 'cat /etc/breenix/boot-target', str(image)],
                                    check=True, capture_output=True)
            self.assertEqual(result.stdout, b'console idle=2\n')


if __name__ == '__main__':
    unittest.main()
