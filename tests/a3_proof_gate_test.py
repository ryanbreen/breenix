#!/usr/bin/env python3
"""Check the A.3 pre-exec boundary without starting a guest."""

import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[1]
GATE = ROOT / 'scripts/a3-proof-gate.py'
B7_SHA256 = '02673d08f54bb898d86caabde146626066955a086b93e2f04c15441bbd7d0b36'
B8_SHA256 = '43b94de9007ccc1793e5470b8e98657d90b067142284959f905822d470240a6b'
B10_SHA256 = 'aef7d625a034aca3f155879cb255c396ec4c9539ec81306d29e20af10190c4c9'
B11_SHA256 = 'a292e7cccc1767659facb869b7620d78022babd8acf64abaff5a693e7a5147f1'
B12_SHA256 = '8483f6ed236804758a11b3296ec11b037c88948f555440d9b71e83e2abba2a71'
B13_SHA256 = '546e7d501b232a71f646ab4d1b4c8d9018397fa103c9856864477f3fcdd9d66d'
B14_SHA256 = '08fafe92da06aa744e2c573da3838d7f19c4f564632c20e974695315ac02b36a'
B15_SHA256 = '446fdc406b26e3fff3a521614a07ed3dcbf58e7851b895fe036f8710d611b8c2'


def module(path):
    spec = importlib.util.spec_from_file_location(path.stem, path)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


class ProofGateTests(unittest.TestCase):
    def test_recipe_and_gate_require_b15(self):
        recipe = (ROOT / 'scripts/build-qemu-gl.sh').read_text()
        self.assertIn('PIN=10.0.12-utm-4d73aaf0-b15', recipe)
        gate = module(GATE)
        self.assertEqual(gate.CURRENT_BUNDLE, '10.0.12-utm-4d73aaf0-b15')
        self.assertEqual(gate.ACCEPTED_BUNDLES, {
            '10.0.12-utm-4d73aaf0-b6':
                '22d535323fa9ea1621c05b810d217818d58e3fed01178b68b5487ae8dcb60877',
            '10.0.12-utm-4d73aaf0-b7': B7_SHA256,
            '10.0.12-utm-4d73aaf0-b8': B8_SHA256,
            '10.0.12-utm-4d73aaf0-b10': B10_SHA256,
            '10.0.12-utm-4d73aaf0-b11': B11_SHA256,
            '10.0.12-utm-4d73aaf0-b12': B12_SHA256,
            '10.0.12-utm-4d73aaf0-b13': B13_SHA256,
            '10.0.12-utm-4d73aaf0-b14': B14_SHA256,
            '10.0.12-utm-4d73aaf0-b15': B15_SHA256,
        })

    def test_new_proof_refuses_historical_bundle_and_unknown_hash(self):
        gate = module(GATE)
        wrapper = ROOT / 'scripts/qemu-ui-launch.sh'
        for bundle, digest, reason in (
                ('10.0.12-utm-4d73aaf0-b6',
                 '22d535323fa9ea1621c05b810d217818d58e3fed01178b68b5487ae8dcb60877',
                 'expected current b15 bundle'),
                ('10.0.12-utm-4d73aaf0-b15', '0' * 64, 'QEMU identity mismatch')):
            with self.subTest(bundle=bundle, sha256=digest):
                qemu = Path('/fixture') / bundle / 'QEMU-GL.app/Contents/MacOS/qemu-system-aarch64'
                with patch.dict(os.environ, BREENIX_QEMU_UI_LAUNCHER=str(wrapper)), \
                        patch.object(gate, 'output', return_value=str(qemu)), \
                        patch.object(gate, 'sha', return_value=digest), \
                        patch.object(gate.subprocess, 'run') as execute:
                    with self.assertRaisesRegex(ValueError, reason):
                        gate.check_chain([str(wrapper), str(qemu), '-accel', 'hvf'])
                    execute.assert_not_called()

    def test_dry_gate_accepts_the_production_wrapper_chain(self):
        self.assertTrue(GATE.is_file(), 'the reusable A.3 proof gate is missing')
        arm = module(ROOT / 'scripts/qemu-arm64.py')
        export = re.search(r'^export BREENIX_QEMU_UI_LAUNCHER="([^"]+)"',
                           (ROOT / 'docker/qemu/lib/qemu-host-lock.sh').read_text(), re.M)
        wrapper = export[1].replace('$_QHL_REPO', str(ROOT))
        qemu = subprocess.check_output([str(ROOT / 'scripts/build-qemu-gl.sh'), '--print-path'],
                                       text=True).strip()
        with tempfile.TemporaryDirectory() as directory:
            serial = str(Path(directory) / 'serial log.txt')
            args = ['-M', 'virt', '-cpu', 'max', '-display', 'none',
                    '-spice', 'unix=on,addr=spice.sock,gl=es',
                    '-device', 'virtio-gpu-gl-device', '-kernel', '/unused/kernel',
                    '-drive', 'if=none,id=ext2,file=/unused/disk image',
                    '-chardev', 'stdio,logfile=' + serial]
            # Exercise main's argv assembly and environment selection. Only the
            # final exec is intercepted.
            with patch.dict(os.environ, BREENIX_QEMU_UI_LAUNCHER=wrapper,
                            BREENIX_QEMU_PRE_EXEC_GATE=str(GATE), BREENIX_ARM64_QEMU_ACCEL='hvf'), \
                    patch.object(sys, 'argv', [str(ROOT / 'scripts/qemu-arm64.py'), qemu, *args]), \
                    patch.object(arm.os, 'execvp') as execute:
                arm.main()
            gate_program, command = execute.call_args.args
            self.assertEqual(gate_program, str(GATE))
            self.assertEqual(command[:3], [str(GATE), wrapper, qemu])
            result = subprocess.run([sys.executable, str(GATE), '--dry-run', *command[1:]],
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            record = json.loads(result.stdout)
            self.assertEqual(record['argv'], command[1:])
            self.assertEqual(record['hashes']['qemu'], B15_SHA256)
            native = subprocess.check_output([wrapper], text=True).strip()
            self.assertEqual(record['native_launcher'], native)
            self.assertNotEqual(native, wrapper)
            for replacement in ([native, *command[2:]], [wrapper, '/wrong/qemu', *command[3:]]):
                refused = subprocess.run([sys.executable, str(GATE), '--dry-run', *replacement],
                                         capture_output=True, text=True)
                self.assertNotEqual(refused.returncode, 0, refused.stdout)

    def test_prediction_precedes_unchanged_exec_and_refusal_stops_it(self):
        self.assertTrue(GATE.is_file(), 'the reusable A.3 proof gate is missing')
        gate = module(GATE)
        argv = ['wrapper', 'signed-qemu', '-accel', 'hvf', 'argument with spaces',
                '-D', '/unused/serial.qemu-trace.log', '-pidfile', '/unused/serial.qemu.pid']
        with tempfile.TemporaryDirectory() as directory:
            config = {'output_dir': directory, 'ledger': str(Path(directory) / 'ledger.jsonl'),
                      'head': 'a' * 40, 'coordinator_line': 266}
            Path(config['ledger']).write_text(json.dumps({'role': 'coordinator', 'text': 'fixture'}) + '\n')
            qemu = Path(directory) / 'bundle/QEMU-GL.app/Contents/MacOS/qemu-system-aarch64'
            qemu.parents[3].mkdir()
            (qemu.parents[3] / 'PINS').write_text('fixture pins\n')
            sampler = Mock(pid=12345)
            sampler.poll.return_value = None
            def execute(program, arguments):
                self.assertEqual(program, argv[0])
                self.assertEqual(arguments, argv)
                prediction = json.loads(Path(config['ledger']).read_text().splitlines()[-1])
                self.assertEqual(prediction['type'], 'prediction')
                self.assertIn('25%', prediction['text'])
                self.assertEqual(json.loads((Path(directory) / 'artifact-gate.json').read_text())['argv'], argv)
            with patch.dict(os.environ, BREENIX_QEMU_CASE_SAMPLE_SERIAL='/unused/serial'), \
                    patch.object(gate, 'check_chain', return_value={'hashes': {}, 'native_launcher': 'native', 'qemu': str(qemu)}), \
                    patch.object(gate, 'check_artifacts', return_value={'suite': 'sha'}) as artifacts, \
                    patch.object(gate, 'check_head') as head, \
                    patch.object(gate, 'check_warnings') as warnings, \
                    patch.object(gate, 'check_coordinator') as coordinator, \
                    patch.object(gate, 'start_sampler', return_value=sampler), \
                    patch.object(gate, 'wait_for_load', return_value={'load1': 8.0, 'waited_s': 2.0,
                                                                   'load_timeout': False}), \
                    patch.object(gate.os, 'execvp', side_effect=execute) as execvp:
                gate.run(argv, config)
                artifacts.assert_called_once()
                warnings.assert_called_once()
                self.assertGreaterEqual(head.call_count, 1)
                self.assertGreaterEqual(coordinator.call_count, 1)
                execvp.assert_called_once()
                execvp.reset_mock()
                artifacts.side_effect = ValueError('boot disk suite differs')
                with self.assertRaisesRegex(ValueError, 'boot disk suite differs'):
                    gate.run(argv, config)
                execvp.assert_not_called()

    def test_load_gate_waits_below_nine_or_reports_the_thirty_minute_limit(self):
        self.assertTrue(GATE.is_file(), 'the reusable A.3 proof gate is missing')
        gate = module(GATE)
        sampler = Mock()
        sampler.poll.return_value = None
        with patch.object(gate, 'read_load', side_effect=[(10.0, 'high'), (8.0, 'low')]), \
                patch.object(gate.time, 'monotonic', side_effect=[0.0, 0.0, 2.0]), \
                patch.object(gate.time, 'sleep') as sleep:
            result = gate.wait_for_load(sampler)
            self.assertEqual(result, {'load1': 8.0, 'waited_s': 2.0, 'load_timeout': False})
            sleep.assert_called_once_with(2)
        with patch.object(gate, 'read_load', return_value=(10.0, 'high')), \
                patch.object(gate.time, 'monotonic', side_effect=[0.0, 1800.0]):
            self.assertEqual(gate.wait_for_load(sampler),
                             {'load1': 10.0, 'waited_s': 1800.0, 'load_timeout': True})


if __name__ == '__main__':
    unittest.main()
