"""Regression checks for the incomplete PR #2642 acceptance report."""
import json
import hashlib
from pathlib import Path
import runpy
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
HEAD = 'a' * 40


class ScreenAcceptance(unittest.TestCase):
    def setUp(self):
        self.api = runpy.run_path(str(ROOT / 'scripts/screen-proof-acceptance.py'))

    def test_gallery_inventory_requires_intents_for_judged_pictures(self):
        sha = 'a' * 64
        serial = (f'SUITE gpu CASE draw/one PASS ms=1 sha256={sha}\n'
                  'SUITE gpu CASE draw/two PASS ms=1\n')
        ends = [['draw/one', 'end'], ['draw/two', 'end']]
        expected = self.api['checkpoint_inventory']('gpu', serial, ends, 'gallery')
        self.assertEqual(expected, [ends[0], ['draw/one', 'intent'], ends[1]])
        self.assertEqual(self.api['checkpoint_inventory']('gpu', serial, ends, 'checkpoints'), ends)
        self.assertEqual(self.api['checkpoint_inventory']('gpu', serial.replace(' sha256=' + sha, ''), ends, 'gallery'), ends)
        # Phase two draws intent frames only in ARM proof captures; the native run is a production companion.
        self.assertEqual(self.api['checkpoint_inventory']('gpu', serial, ends, 'gallery', 'metal'), ends)

    def test_gallery_inventory_requires_numbered_pages_from_manifest(self):
        serial='SUITE gpu CASE performance/upload-bandwidth PASS ms=1 sha256='+'a'*64+'\n'
        expected=self.api['checkpoint_inventory']('gpu',serial,[],'gallery')
        self.assertEqual(expected,[['performance/upload-bandwidth','intent-p1'],['performance/upload-bandwidth','intent-p2']])

    def test_gallery_gate_keeps_failed_boot_records_and_requires_both_sets(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            (p / 'run.json').write_text(json.dumps(dict(id='failed', platform='qemu',
                arch='aarch64', mode='suite', suites=['gpu', 'breengel'], screenProof=True)))
            for name, value in [('commit', HEAD), ('dirty', '0'), ('ended', '1'), ('exit-status', '1')]:
                (p / name).write_text(value)
            failure = 'SUITE gpu CASE isolation/irq-masked-bound FAIL ms=1 msg=1370 us; bound 500'
            done = 'SUITE gpu DONE passed=169 failed=1 skipped=0 total=170'
            (p / 'serial.txt').write_text(failure + '\n' + done + '\n')
            report = self.api['accept'](HEAD, {'arm-gpu': p}, phase='gallery')
            self.assertFalse(report['proven'])
            self.assertEqual(report['phase'], 'gallery')
            row = report['captures']['arm-gpu']
            self.assertEqual(row['exitStatus'], '1')
            self.assertEqual(row['failedCases'], [failure])
            self.assertEqual(row['done'], [done])
            self.assertIn('unsuccessful', row['failure'])
            for suite in ('gpu', 'breengel'):
                self.assertIn(f'missing {suite} candidates', report['failures'])

    def test_gallery_set_requires_exact_serial_pixels_and_capture_provenance(self):
        exporter = runpy.run_path(str(ROOT / 'tools/screen-gallery/export.py'))
        importer = runpy.run_path(str(ROOT / 'scripts/screens/approve.py'))
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / 'manifest.json'
            pixels = bytes([3, 2, 1, 255])
            sha = hashlib.sha256(pixels).hexdigest()
            row = dict(suite='gpu', case='draw/one', checkpoint='intent', mode='1x1',
                       binding='1x1', sha256=sha, boot_id='boot-gpu', commit=HEAD,
                       title='One', contract_section='test', intent='One', png='one.png')
            def write(rows):
                p.write_text(json.dumps(dict(version=1,
                    candidates_id=importer['candidates_id'](rows), rows=rows)))
            (p.parent / 'one.png').write_bytes(exporter['png'](1, 1, pixels))
            serial = f'SUITE gpu SCREEN draw/one intent sha256={sha} mode=1x1 binding=1x1\n'
            write([row])
            checked = self.api['check_gallery_set'](p, 'gpu', 'boot-gpu', HEAD, serial)
            self.assertEqual(checked['rows'], 1)
            for field, value in [('suite', 'breengel'), ('boot_id', 'other'),
                                 ('commit', 'b' * 40), ('binding', '2x2')]:
                with self.subTest(field=field):
                    write([dict(row, **{field: value})])
                    with self.assertRaises(ValueError):
                        self.api['check_gallery_set'](p, 'gpu', 'boot-gpu', HEAD, serial)
            write([])
            with self.assertRaisesRegex(ValueError, 'inventory'):
                self.api['check_gallery_set'](p, 'gpu', 'boot-gpu', HEAD, serial)
            write([row])
            (p.parent / 'one.png').write_bytes(exporter['png'](1, 1, bytes([4, 2, 1, 255])))
            with self.assertRaisesRegex(ValueError, 'digest'):
                self.api['check_gallery_set'](p, 'gpu', 'boot-gpu', HEAD, serial)

    def test_qemu_recorder_suite_list_and_combined_capture_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            boot = dict(id='combined', platform='qemu', arch='aarch64', mode='suite',
                        suites=['gpu', 'breengel'], screenProof=True)
            for name, value in [('commit', HEAD), ('dirty', '0'), ('ended', '1'), ('exit-status', '0')]:
                (p / name).write_text(value)
            def write():
                (p / 'run.json').write_text(json.dumps(boot))
            write()
            seen = {}
            for name, suite in [('arm-gpu', 'gpu'), ('arm-breengel', 'breengel')]:
                identity = self.api['capture_identity'](p, HEAD, suite, 'qemu')
                self.api['register_capture'](seen, identity, name, p)
            with self.assertRaisesRegex(ValueError, 'distinct'):
                self.api['register_capture'](seen, identity, 'arm-breengel', p / 'copy')
            for selection in ([], ['gpu'], ['gpu', 'gpu', 'breengel'], 'gpu,breengel'):
                boot['suites'] = selection
                write()
                with self.subTest(selection=selection):
                    with self.assertRaisesRegex(ValueError, 'suite'):
                        self.api['capture_identity'](p, HEAD, 'breengel', 'qemu')
            boot.update(suites=['gpu', 'breengel'], suite='other')
            write()
            with self.assertRaisesRegex(ValueError, 'suite'):
                self.api['capture_identity'](p, HEAD, 'gpu', 'qemu')
            boot.pop('suite')
            write()
            (p / 'exit-status').write_text('1')
            with self.assertRaisesRegex(ValueError, 'unsuccessful'):
                self.api['capture_identity'](p, HEAD, 'gpu', 'qemu')

    def test_combined_gallery_requires_both_suite_inventories_and_one_provenance(self):
        exporter = runpy.run_path(str(ROOT / 'tools/screen-gallery/export.py'))
        importer = runpy.run_path(str(ROOT / 'scripts/screens/approve.py'))
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / 'manifest.json'
            pixels = bytes([3, 2, 1, 255])
            sha = hashlib.sha256(pixels).hexdigest()
            rows = [dict(suite=suite, case='draw/one', checkpoint='intent', mode='1x1',
                         binding='1x1', sha256=sha, boot_id='combined', commit=HEAD,
                         title='One', contract_section='test', intent='One', png='one.png')
                    for suite in ('gpu', 'breengel')]
            (p.parent / 'one.png').write_bytes(exporter['png'](1, 1, pixels))
            serial = ''.join(f'SUITE {suite} SCREEN draw/one intent sha256={sha} mode=1x1 binding=1x1\n'
                             for suite in ('gpu', 'breengel'))
            def write(values):
                p.write_text(json.dumps(dict(version=1,
                    candidates_id=importer['candidates_id'](values), rows=values)))
            write(rows)
            for suite in ('gpu', 'breengel'):
                self.assertEqual(self.api['check_gallery_set'](
                    p, suite, 'combined', HEAD, serial)['rows'], 1)
            write(rows[:1])
            with self.assertRaisesRegex(ValueError, 'inventory'):
                self.api['check_gallery_set'](p, 'breengel', 'combined', HEAD, serial)
            for field, value in [('boot_id', 'other'), ('commit', 'b' * 40), ('suite', 'unknown')]:
                write([rows[0], dict(rows[1], **{field: value})])
                with self.subTest(field=field):
                    with self.assertRaises(ValueError):
                        self.api['check_gallery_set'](p, 'gpu', 'combined', HEAD, serial)
            write(rows)
            (p.parent / 'one.png').write_bytes(exporter['png'](1, 1, bytes([4, 2, 1, 255])))
            with self.assertRaisesRegex(ValueError, 'digest'):
                self.api['check_gallery_set'](p, 'gpu', 'combined', HEAD, serial)

    def test_failed_combined_capture_retains_suite_scoped_verdicts(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            (p / 'exit-status').write_text('1')
            (p / 'serial.txt').write_text(
                'SUITE gpu CASE isolation/irq-masked-bound FAIL ms=1 msg=1370 us; bound 500\n'
                'SUITE gpu DONE passed=169 failed=1 skipped=0 total=170\n'
                'SUITE breengel DONE passed=401 failed=0 skipped=0 total=401\n')
            gpu = self.api['capture_facts'](p, 'gpu')
            breengel = self.api['capture_facts'](p, 'breengel')
            self.assertEqual(len(gpu['failedCases']), 1)
            self.assertEqual(breengel['failedCases'], [])
            self.assertEqual(gpu['done'], ['SUITE gpu DONE passed=169 failed=1 skipped=0 total=170'])
            self.assertEqual(breengel['done'], ['SUITE breengel DONE passed=401 failed=0 skipped=0 total=401'])
            self.assertEqual(breengel['exitStatus'], '1')

    def test_truncated_screen_records_are_reported_as_invalid(self):
        for suffix in ('', 'draw/one', 'draw/one end'):
            with self.subTest(suffix=suffix):
                with self.assertRaisesRegex(ValueError, 'malformed SCREEN'):
                    self.api['screen_inventory']('gpu', 'SUITE gpu SCREEN ' + suffix)

    def test_cross_target_pictures_and_unobservable_are_distinct(self):
        digest = 'a' * 64
        native = (f'SUITE gpu SCREEN profile/example end sha256={digest} mode=2x1 binding=2x1\n'
                  'SUITE gpu SCREEN readback/lost end unobservable reason=target-invalidated errno=5 eio_reason=1 failed_submission=1\n')
        arm = native.replace(' unobservable reason=target-invalidated errno=5 eio_reason=1 failed_submission=1',
                             f' sha256={digest} mode=2x1 binding=2x1')
        pictures, declarations = self.api['screen_inventory']('gpu', native)
        self.assertEqual(len(pictures), 1)
        self.assertEqual(len(declarations), 1)
        self.assertNotIn(('readback/lost', 'end'), pictures)
        self.assertEqual(self.api['compare_pictures'](pictures, self.api['screen_inventory']('gpu', arm)[0]), 1)
        with self.assertRaisesRegex(ValueError, 'digest'):
            self.api['compare_pictures'](pictures, self.api['screen_inventory']('gpu', arm.replace(digest, 'b' * 64, 1))[0])

    def test_cross_target_difference_requires_both_references(self):
        key = ('draw/example', 'end')
        native, arm = {key: 'a' * 64}, {key: 'b' * 64}
        references = {('gt710', 'gpu', *key): {'sha256': native[key]},
                      ('arm64', 'gpu', *key): {'sha256': arm[key]}}
        self.assertEqual(self.api['compare_pictures'](native, arm, references), 1)
        del references[('gt710', 'gpu', *key)]
        with self.assertRaisesRegex(ValueError, 'cross-target digest differs'):
            self.api['compare_pictures'](native, arm, references)

    def test_native_pair_cannot_prove_tandem_acceptance(self):
        failures = self.api['missing_captures']({'console': Path('c'), 'gpu': Path('g')})
        self.assertEqual(failures, ['missing arm-gpu capture', 'missing arm-breengel capture'])

    def test_cross_target_requires_a_compared_picture(self):
        digest = 'a' * 64
        native = {('draw/one', 'end'): digest}
        arm = {('draw/two', 'end'): digest}
        for left, right in (({}, {}), ({}, arm), (native, {}), (native, arm)):
            with self.subTest(native=left, arm=right):
                with self.assertRaisesRegex(ValueError, 'no cross-target pictures compared'):
                    self.api['compare_pictures'](left, right)

    def test_stale_arm_and_mismatched_native_tools_are_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            boot = dict(id='fixture', platform='qemu', arch='aarch64', mode='suite', suite='gpu')
            for name, text in [('commit', HEAD), ('dirty', '0'), ('ended', '1'), ('exit-status', '0')]:
                (p / name).write_text(text)
            (p / 'run.json').write_text(json.dumps(boot))
            self.api['capture_identity'](p, HEAD, 'gpu', 'qemu')
            with self.assertRaisesRegex(ValueError, 'commit'):
                self.api['capture_identity'](p, 'b' * 40, 'gpu', 'qemu')
            boot.update(platform='metal', arch='x86_64', commit=HEAD, toolsCommit='b' * 40,
                        kind='boot', evidenceEligible=True,
                        build=dict(commit=HEAD, profile='production', features=[]))
            (p / 'metal-run.json').write_text(json.dumps(boot))
            with self.assertRaisesRegex(ValueError, 'tools'):
                self.api['capture_identity'](p, HEAD, 'gpu', 'metal')

    def test_overlap_is_counted_once_and_keeps_both_boots(self):
        rows = self.api['check_inventory']({
            'console-boot': [{'id': 'graphics/channel', 'result': 'PASS'},
                             {'id': 'recovery/fault-reset', 'result': 'PASS'}],
            'gpu-boot': [{'id': 'graphics/channel', 'result': 'PASS'}],
        })
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows['graphics/channel'], ['console-boot', 'gpu-boot'])
        with self.assertRaisesRegex(ValueError, 'failed'):
            self.api['check_inventory']({'gpu': [{'id': 'graphics/channel', 'result': 'FAIL'}]})

    def test_reset_requires_its_own_pending_case_and_reset_witness(self):
        names = ['submit/device-reset-recovers', 'textures/upload-visibility', 'isolation/killable-wait']
        lines = []
        for name in names:
            lines += [f'SUITE gpu WAIT {name} until=5000 for=4000 result=reset-ms',
                      'GT710_NATIVE_FAULT reason=shared core requested reset instance=0x1000 epoch=1 put=2 registers=[]',
                      f'SUITE gpu VALUE {name} reset-ms=4002ms',
                      f'SUITE gpu CASE {name} PASS ms=5000']
        serial = '\n'.join(lines) + '\n'
        rows = self.api['reset_faults'](serial, names)
        self.assertEqual([r['case'] for r in rows], names)
        for row in rows:
            self.assertIn('WITHHOLD_ALL', row['cause'])
            self.assertIn('source', row)
        for bad in [serial.replace('shared core requested reset', 'GR trap', 1),
                    serial.replace('VALUE textures/upload-visibility reset-ms=',
                                   'VALUE textures/copy-region reset-ms='),
                    serial.replace('CASE isolation/killable-wait PASS', 'CASE isolation/killable-wait FAIL'),
                    'GT710_NATIVE_FAULT reason=shared core requested reset\n' + serial]:
            with self.assertRaises(ValueError):
                self.api['reset_faults'](bad, names)

    def test_exported_metal_metadata_uses_full_run_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            boot = dict(id='fixture-metal', platform='metal', arch='x86_64', mode='suite',
                        suite='gpu', commit=HEAD, toolsCommit=HEAD, kind='boot',
                        evidenceEligible=True,
                        build=dict(commit=HEAD, profile='production', features=[]))
            (p / 'run.json').write_text(json.dumps(boot))
            for name, text in [('commit', HEAD), ('dirty', '0'), ('ended', '1'), ('exit-status', '0')]:
                (p / name).write_text(text)
            self.assertEqual(self.api['capture_identity'](p, HEAD, 'gpu', 'metal')['toolsCommit'], HEAD)
            # Falling back to run.json must still verify its actual tools commit.
            boot['toolsCommit'] = 'b' * 40
            (p / 'run.json').write_text(json.dumps(boot))
            with self.assertRaisesRegex(ValueError, 'tools'):
                self.api['capture_identity'](p, HEAD, 'gpu', 'metal')

    def test_reset_witness_may_precede_fault_only_in_its_pending_case(self):
        names = ['submit/watchdog-quarantine', *self.api['RESET_SOURCES']]
        previous = f'SUITE gpu CASE {names[0]} PASS ms=2107'
        value = f'SUITE gpu VALUE {names[1]} reset-ms=4001ms expect=4000..4850ms'
        fault = ('GT710_NATIVE_FAULT reason=shared core requested reset '
                 'instance=0x1000 epoch=1 put=2 registers=[]')
        lines = [previous]
        for name in names[1:]:
            lines += [f'SUITE gpu WAIT {name} until=5000 for=4000 result=reset-ms',
                      value if name == names[1] else f'SUITE gpu VALUE {name} reset-ms=4627ms',
                      fault, f'SUITE gpu CASE {name} PASS ms=5107']
        serial = '\n'.join(lines) + '\n'
        rows = self.api['reset_faults'](serial, names)
        self.assertEqual([row['case'] for row in rows], names[1:])
        self.assertIn(value, rows[0]['witnesses'])
        for bad in [serial.replace(value + '\n', '', 1),
                    serial.replace(value + '\n', '', 1).replace(previous, value + '\n' + previous, 1),
                    serial.replace(fault, fault + '\n' + value, 1)]:
            with self.subTest(serial=bad):
                with self.assertRaisesRegex(ValueError, 'reset-ms witness'):
                    self.api['reset_faults'](bad, names)

    def test_events_are_required_only_for_metal(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name, platform, arch in [('arm-gpu', 'qemu', 'aarch64'),
                                         ('gpu', 'metal', 'x86_64')]:
                p = root / name
                p.mkdir()
                boot = dict(id=name, platform=platform, arch=arch, mode='suite', suite='gpu',
                            commit=HEAD, toolsCommit=HEAD, kind='boot', evidenceEligible=True,
                            build=dict(commit=HEAD, profile='production', features=[]))
                (p / 'run.json').write_text(json.dumps(boot))
                for filename, value in [('commit', HEAD), ('dirty', '0'), ('ended', '1'),
                                        ('exit-status', '0'), ('serial.txt', '')]:
                    (p / filename).write_text(value)
            report = self.api['accept'](HEAD, {'arm-gpu': root / 'arm-gpu', 'gpu': root / 'gpu'})
            self.assertNotIn('events.jsonl', report['captures']['arm-gpu']['failure'])
            self.assertIn('events.jsonl', report['captures']['gpu']['failure'])
            for event in ('console-gap', 'console-gap-start', 'console-gap-end', 'capture-incomplete'):
                events = [dict(event=event), dict(event='power-off', off=True), dict(event='closed')]
                (root / 'gpu/events.jsonl').write_text('\n'.join(map(json.dumps, events)))
                report = self.api['accept'](HEAD, {'gpu': root / 'gpu'})
                with self.subTest(event=event):
                    self.assertIn('lacks clean close', report['captures']['gpu']['failure'])

    def test_native_raster_join_uses_the_edid_dimensions(self):
        from gt710_runtime_catalogue_test import API, BOARD_TEXT, row, text
        native = dict(API)
        rows = [row(0), row(1), row(2)]
        serial = BOARD_TEXT + text(rows)
        self.api['check_runtime_display'](serial, native)
        rows[1]['raster'][1] = 1280 | 800 << 16
        with self.assertRaisesRegex(ValueError, 'runtime raster differs'):
            self.api['check_runtime_display'](BOARD_TEXT + text(rows), native)


if __name__ == '__main__':
    unittest.main()
