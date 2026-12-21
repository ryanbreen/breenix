#!/usr/bin/env python3
"""Exercise screen verdicts with small serial and approval-table fixtures."""
import json
import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCORER = ROOT / 'scripts/screen-verdict.py'
DIGEST = 'a' * 64
CONFIG = 'c' * 64
spec = importlib.util.spec_from_file_location('screen_verdict', SCORER)
scorer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scorer)


class ScreenVerdictTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        self.manifest = {'id': 'gpu', 'categories': [{'id': 'draw', 'cases': [{'id': 'one'}, {'id': 'two'}]}]}
        self.entry = {'suite': 'gpu', 'case': 'draw/one', 'checkpoint': 'end',
                      'sha256': DIGEST, 'mode': '1280x800',
                      'native': [{'out': 'sor0', 'raster': '1280x1024', 'config': CONFIG,
                                  'crc': '12345678', 'crc2': '87654321'}]}
        self.line = f'SUITE gpu SCREEN draw/one end sha256={DIGEST} mode=1280x800 binding=1280x800'

    def run_score(self, lines, *, entries=None, args=(), include_cases=True, proof=False):
        (self.dir / 'manifest.json').write_text(json.dumps(self.manifest))
        (self.dir / 'table.json').write_text(json.dumps({'version': 1, 'entries': [self.entry] if entries is None else entries}))
        (self.dir / 'run.json').write_text(json.dumps({'screenProof': proof}))
        prefix = ['SUITE gpu CASE draw/one PASS ms=1', 'SUITE gpu CASE draw/two PASS ms=1'] if include_cases else []
        (self.dir / 'serial.txt').write_text('\n'.join(['SUITE gpu START cases=2' + (' screen_proof=on' if proof else '')] + prefix + lines) + '\n')
        return subprocess.run([sys.executable, str(SCORER), str(self.dir / 'manifest.json'),
                               str(self.dir / 'serial.txt'), '--table', str(self.dir / 'table.json'),
                               '--run', str(self.dir / 'run.json'), *args], capture_output=True, text=True)

    def test_checkpoint_modes(self):
        intent = dict(self.entry, checkpoint='intent')
        intent_line = self.line.replace(' end ', ' intent ')
        table = {'version': 1, 'entries': [self.entry, intent]}
        def score(lines, guest, host):
            start = 'SUITE gpu START cases=2' + (' screen_proof=on' if guest else '')
            serial = '\n'.join([start, 'SUITE gpu CASE draw/one PASS ms=1'] + lines)
            return scorer.score(self.manifest, serial, table, run={'screenProof': host})
        for mode in (False, True):
            with self.subTest(missing_end=mode), self.assertRaises(ValueError):
                score([intent_line] if mode else [], mode, mode)
        self.assertEqual(score([self.line], False, False)[0], 1)
        with self.assertRaises(ValueError):
            score([self.line], True, True)
        with self.assertRaises(ValueError):
            score([self.line, intent_line], False, False)
        for guest, host in ((True, False), (False, True)):
            with self.subTest(guest=guest, host=host), self.assertRaises(ValueError):
                score([self.line, intent_line], guest, host)
        self.assertEqual(score([self.line, intent_line], True, True)[0], 2)

    def test_numbered_intents_are_proof_only_and_each_page_is_required(self):
        pages=[dict(self.entry,checkpoint=f'intent-p{n}') for n in (1,2)]
        lines=[self.line.replace(' end ',f' intent-p{n} ') for n in (1,2)]
        result=self.run_score([self.line,*lines],entries=[self.entry,*pages])
        self.assertNotEqual(result.returncode,0,result.stdout)
        self.assertIn('intent checkpoint in production',result.stdout)
        self.assertEqual(self.run_score([self.line,*lines],entries=[self.entry,*pages],proof=True).returncode,0)
        self.assertNotEqual(self.run_score([self.line,lines[0]],entries=[self.entry,*pages],proof=True).returncode,0)
        # A prior unpaged approval cannot approve either numbered checkpoint.
        result=self.run_score([self.line,*lines],entries=[self.entry,dict(self.entry,checkpoint='intent')],proof=True)
        self.assertNotEqual(result.returncode,0,result.stdout)

    def test_match_and_unapproved(self):
        extra = f'SUITE gpu SCREEN draw/two intent sha256={DIGEST} mode=1280x800 binding=1280x800'
        result = self.run_score([self.line, extra], proof=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('SCREENS PASS approved=1 matched=1 unapproved=1', result.stdout)
        self.assertIn('draw/two intent', result.stdout)

    def test_a_look_picture_is_judged_only_in_its_look(self):
        row = dict(self.entry, targets=['arm64'], look='current')
        other = self.line.replace(DIGEST, 'b' * 64)

        def score(lines, entries=(row,)):
            serial = '\n'.join(['SUITE gpu START cases=2', 'SUITE gpu CASE draw/one PASS ms=1', *lines])
            differs = []
            result = scorer.score(self.manifest, serial, {'version': 2, 'entries': list(entries)},
                                  target='arm64', look_differs=differs)
            return result, differs
        look = lambda name: f'SUITE gpu VALUE draw/one look-{name}=1bool'
        # In its look the picture is judged, and another picture fails.
        self.assertEqual(score([look('current'), self.line]), ((1, []), []))
        with self.assertRaisesRegex(ValueError, 'digest or mode mismatch'):
            score([look('current'), other])
        # In another look it is reported and not judged, whatever the picture.
        self.assertEqual(score([look('alt'), other]), ((0, []), [('draw/one', 'end', 'alt', 'current')]))
        # A case that does not say its look, or says two, fails; a row without a look is judged as before.
        with self.assertRaisesRegex(ValueError, 'reports no look'):
            score([self.line])
        with self.assertRaisesRegex(ValueError, 'two looks'):
            score([look('current'), look('alt'), self.line])
        plain = {k: v for k, v in row.items() if k != 'look'}
        self.assertEqual(score([self.line], [plain]), ((1, []), []))

    def test_target_references_require_their_own_mode_and_digest(self):
        arm = dict(self.entry, targets=['arm64'])
        gt = dict(self.entry, targets=['gt710'], mode='1280x1024', sha256='b' * 64)
        gt_line = self.line.replace('1280x800', gt['mode']).replace(DIGEST, gt['sha256'])

        def score(line, target, entries):
            serial = '\n'.join(['SUITE gpu START cases=2', 'SUITE gpu CASE draw/one PASS ms=1', line])
            return scorer.score(self.manifest, serial, {'version': 2, 'entries': entries}, target=target)

        # An identical reading on the other target is still unapproved.
        for target, line, other in [('gt710', self.line, arm), ('arm64', gt_line, gt)]:
            with self.subTest(other_target=target):
                self.assertEqual(score(line, target, [other]), (0, [('draw/one', 'end')]))
        for target, line, own, other in [('arm64', self.line, arm, gt), ('gt710', gt_line, gt, arm)]:
            with self.subTest(target=target):
                self.assertEqual(score(line, target, [arm, gt]), (1, []))
                for wrong in (line.replace(own['sha256'], other['sha256']),
                              line.replace(own['mode'], other['mode'])):
                    with self.assertRaisesRegex(ValueError, 'digest or mode mismatch'):
                        score(wrong, target, [arm, gt])
        with self.assertRaisesRegex(ValueError, 'target differs'):
            scorer.score(self.manifest, 'SUITE gpu START cases=2', {'version': 2, 'entries': [arm, gt]},
                         run={'platform': 'metal', 'arch': 'x86_64'}, target='arm64')

    def test_native_fold_requires_every_page_and_every_exact_approval(self):
        case = 'performance/readback-time-2560'
        manifest = {'id': 'gpu', 'categories': [
            {'id': 'performance', 'cases': [{'id': 'readback-time-2560'}]}]}
        copied = dict(self.entry, case=case, checkpoint='intent', targets=['arm64', 'gt710'],
                      mode='2560x1600')
        rows = [dict(copied, checkpoint=f'intent-p{page}', mode='1280x1024',
                     targets=['gt710']) for page in range(1, 5)]
        start = ['SUITE gpu START cases=1 screen_proof=on', f'SUITE gpu CASE {case} PASS ms=1']
        lines = [f"SUITE gpu SCREEN {case} {row['checkpoint']} sha256={DIGEST} "
                 'mode=1280x1024 binding=1280x1024' for row in rows]

        def score(records, entries):
            return scorer.score(manifest, '\n'.join(start + records), {'version': 2, 'entries': entries},
                                run={'screenProof': True}, target='gt710')

        with self.assertRaisesRegex(ValueError, 'missing checkpoint .* intent-p4'):
            score(lines[:-1], [copied])
        with self.assertRaisesRegex(ValueError, 'unapproved checkpoint .* intent-p1'):
            score(lines, [copied])
        arm = dict(copied, targets=['arm64'])
        self.assertEqual(score(lines, [arm, *rows]), (4, []))
        with self.assertRaisesRegex(ValueError, 'digest or mode mismatch .* intent-p4'):
            score([*lines[:-1], lines[-1].replace(DIGEST, 'b' * 64)], [arm, *rows])

    def test_offscreen_end_is_a_target_capability(self):
        table = {'version': 2, 'entries': [dict(self.entry, targets=['arm64'])],
                 'hardwareAbsent': [{'target': 'gt710', 'suite': 'gpu', 'case': 'draw/one',
                                     'checkpoint': 'end', 'reason': 'oversized-offscreen',
                                     'surface': '2560x1600', 'display': '1280x1024'}]}
        serial = 'SUITE gpu START cases=2\nSUITE gpu CASE draw/one PASS ms=1\n'
        self.assertEqual(scorer.score(self.manifest, serial, table, target='gt710'), (0, []))
        with self.assertRaisesRegex(ValueError, 'hardware-absent checkpoint'):
            scorer.score(self.manifest, serial + self.line, table, target='gt710')
        with self.assertRaisesRegex(ValueError, 'missing checkpoint'):
            scorer.score(self.manifest, serial, table, target='arm64')
        self.assertEqual(scorer.score(self.manifest, serial + self.line, table, target='arm64'), (1, []))

    def test_missing_mismatch_duplicate_error_and_bad_records(self):
        cases = [[], [self.line.replace(DIGEST, 'b' * 64)],
                 [self.line.replace('1280x800', '640x480')], [self.line, self.line],
                 ['SUITE gpu SCREEN draw/one end error=readback-failed'],
                 [self.line.replace('draw/one', 'draw/unknown')],
                 [self.line + ' bad=field']]
        for lines in cases:
            with self.subTest(lines=lines):
                result = self.run_score(lines)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn('SCREENS FAIL:', result.stdout)

    def test_checkpoint_must_follow_its_case(self):
        result = self.run_score([self.line, 'SUITE gpu CASE draw/one PASS ms=1'], include_cases=False)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('precedes CASE', result.stdout)

    def test_binding_geometry(self):
        line = self.line.replace('binding=1280x800', 'binding=2560x1600')
        self.assertEqual(self.run_score([line]).returncode, 0)
        self.assertNotEqual(self.run_score([self.line.split(' binding=')[0]]).returncode, 0)
        for binding in ['640x480', '2560x0', 'unknown', '2560x1600 extra=1']:
            self.assertNotEqual(self.run_score([self.line.replace('binding=1280x800', 'binding=' + binding)]).returncode, 0)

    def test_native_crc_and_configuration(self):
        args = ('--native', '--config', CONFIG)
        suffix = ' crc=12345678 crc2=87654321 raster=1280x1024 out=sor0'
        self.assertEqual(self.run_score([self.line + suffix], args=args).returncode, 0)
        for line in [self.line, self.line + suffix.replace('12345678', '11111111'),
                     self.line + suffix.replace('87654321', '11111111'),
                     self.line + suffix.replace('sor0', 'sor1')]:
            with self.subTest(line=line):
                self.assertNotEqual(self.run_score([line], args=args).returncode, 0)
        self.assertNotEqual(self.run_score([self.line + suffix], args=('--native', '--config', 'd' * 64)).returncode, 0)

    def test_declared_end_is_listed_but_not_eligible(self):
        for reason in ['device-reset', 'target-invalidated']:
            line = f'SUITE gpu SCREEN draw/one end unobservable reason={reason} errno=5 eio_reason=4 failed_submission=1234'
            result = self.run_score([line], entries=[])
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn('unapproved=0', result.stdout)
            self.assertIn(f'INELIGIBLE draw/one end reason={reason}', result.stdout)
            self.assertNotEqual(self.run_score([line]).returncode, 0,
                                'a declared record cannot satisfy an approved digest')
        for line in [
            'SUITE gpu SCREEN draw/one end unobservable reason=device-error',
            'SUITE gpu SCREEN draw/one intent unobservable reason=device-reset',
            'SUITE gpu SCREEN draw/one end error=readback-failed errno=110 eio_reason=0 failed_submission=0',
        ]:
            self.assertNotEqual(self.run_score([line], entries=[]).returncode, 0)

    def test_host_capture_mismatch(self):
        capture = self.dir / 'captures/gpu/draw/one/end.sha256'
        capture.parent.mkdir(parents=True)
        capture.write_text(DIGEST + '\n')
        args = ('--host-captures', str(self.dir / 'captures'))
        self.assertEqual(self.run_score([self.line], args=args).returncode, 0)
        capture.write_text('b' * 64 + '\n')
        self.assertNotEqual(self.run_score([self.line], args=args).returncode, 0)


if __name__ == '__main__':
    unittest.main()
