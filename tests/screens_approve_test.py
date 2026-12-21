"""Approval importer checks using synthetic decisions, pictures and native runs."""
import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / 'scripts/screens/approve.py'
spec = importlib.util.spec_from_file_location('screens_table', ROOT / 'tests/screens_table_test.py')
table_check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(table_check)
spec = importlib.util.spec_from_file_location('screens_approve', SCRIPT)
approve = importlib.util.module_from_spec(spec)
spec.loader.exec_module(approve)


def canonical_id(rows):
    return hashlib.sha256(json.dumps({'version': 1, 'rows': rows}, sort_keys=True,
                          separators=(',', ':'), ensure_ascii=False).encode()).hexdigest()


class ApproveTest(unittest.TestCase):
    def test_vigil_entry_authors_and_marked_nondecisions(self):
        decision=self.decisions['entries'][0]
        decision.update(by='agent',evidence='Exact pixel check and independent Opus review match.',delegation=approve.DELEGATION)
        mark={k:self.rows[1][k] for k in approve.PICTURE}
        mark.update(state='investigating',issue='#2678',reason='Operator decision pending',marked_at='2026-11-07T14:00:00Z')
        self.decisions['entries']=[decision]
        self.decisions['non_decisions']=[mark]
        self.save_decisions()
        rows=self.run_import()
        self.assertEqual(len(rows),1)
        self.assertEqual(rows[0]['approval']['by'],'agent')
        self.assertEqual(rows[0]['approval']['evidence'],decision['evidence'])
        for bad in [dict(mark,state='approve'),dict(mark,sha256='invalid'),
                    dict(mark,sha256='e'*64),dict(mark,unexpected=1)]:
            self.decisions['non_decisions']=[bad];self.save_decisions();self.run_import(good=False)
        self.decisions['non_decisions']=[mark]
        decision['verdict']='reject';decision['reason']='Agent cannot reject'
        self.save_decisions();self.run_import(good=False)

    def test_utc_decision_works_with_python39_timestamp_parser(self):
        parser = approve.datetime

        class Python39Datetime:
            @staticmethod
            def fromisoformat(stamp):
                if stamp.endswith('Z'):
                    raise ValueError('Invalid isoformat string')
                return parser.fromisoformat(stamp)

        self.decisions['entries'][0]['decided_at'] = '2026-11-02T13:00:00Z'
        with patch.object(approve, 'datetime', Python39Datetime):
            approve.approval_export(self.decisions)

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.table = self.root / 'screens.json'
        self.table.write_text('{"version":1,"entries":[]}\n')
        self.pictures = self.root / 'candidates'
        self.pictures.mkdir()
        self.manifest = self.pictures / 'manifest.json'
        self.approval = self.root / 'decisions.json'
        self.rows = []
        for index, rgb in enumerate(((1, 2, 3), (4, 5, 6))):
            name = f'{index:05d}.png'
            Image.new('RGB', (2, 1), rgb).save(self.pictures / name)
            digest = hashlib.sha256(bytes((*reversed(rgb), 255)) * 2).hexdigest()
            self.rows.append(dict(suite='gpu', case=f'draw/picture-{index}', checkpoint='end',
                                 mode='2x1', binding='2x1', sha256=digest, title='Picture',
                                 contract_section='docs/gui/gpu.md §1.10', intent='Draw a picture',
                                 boot_id='capture-1', commit='a' * 40, png=name))
        self.save_candidates()
        self.decisions = {'candidates': canonical_id(self.rows), 'by': 'operator', 'entries': [
            {**{k: row[k] for k in ('suite', 'case', 'checkpoint', 'mode', 'sha256')},
             'verdict': 'approve' if i == 0 else 'reject', 'reason': '' if i == 0 else 'Wrong picture',
             'decided_at': '2026-11-02T08:00:00-05:00'} for i, row in enumerate(self.rows)]}
        self.save_decisions()

    def save_candidates(self):
        self.manifest.write_text(json.dumps({'version': 1, 'candidates_id': canonical_id(self.rows),
                                             'rows': self.rows}))

    def save_decisions(self):
        self.approval.write_text(json.dumps(self.decisions) + '\n')

    def run_import(self, native=None, good=True, target=None, verdicts=None, look=None):
        before = self.table.read_bytes()
        saved = {p.name: p.read_bytes() for p in (self.root / 'approvals').glob('*')}
        cmd = [sys.executable, str(SCRIPT), '--table', str(self.table)]
        if target is not None:
            cmd += ['--target', target]
        if look is not None:
            cmd += ['--look', look]
        if verdicts is not None:
            cmd += ['--verdicts', str(verdicts)]
        cmd += ['--native', str(native)] if native else [str(self.manifest), str(self.approval)]
        result = subprocess.run(cmd, capture_output=True, text=True)
        if good:
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
            table_check.validate(self.table)
            return json.loads(self.table.read_text())['entries']
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('approve failed:', result.stderr)
        self.assertEqual(self.table.read_bytes(), before)
        self.assertEqual({p.name: p.read_bytes() for p in (self.root / 'approvals').glob('*')}, saved)

    def test_arm_decision_does_not_replace_gt710_reference(self):
        original = self.run_import()[0]
        table = {'version': 2, 'entries': [dict(original, targets=['arm64', 'gt710'])]}
        self.table.write_text(json.dumps(table))
        name = self.rows[0]['png']
        Image.new('RGB', (2, 1), (6, 5, 4)).save(self.pictures / name)
        digest = hashlib.sha256(bytes((4, 5, 6, 255)) * 2).hexdigest()
        self.rows[0]['sha256'] = digest
        self.save_candidates()
        self.decisions['candidates'] = canonical_id(self.rows)
        self.decisions['entries'][0]['sha256'] = digest
        self.save_decisions()
        self.run_import(good=False)
        rows = self.run_import(target='arm64')
        self.assertEqual({tuple(row['targets']): row['sha256'] for row in rows},
                         {('arm64',): digest, ('gt710',): original['sha256']})

    def test_gt710_coordinator_requires_exact_judged_capture(self):
        original = self.run_import()[0]
        self.table.write_text(json.dumps({'version': 2, 'entries': [dict(original, targets=['arm64', 'gt710'])]}))
        row = self.rows[0]
        Image.new('RGB', (2, 1), (6, 5, 4)).save(self.pictures / row['png'])
        row['sha256'] = hashlib.sha256(bytes((4, 5, 6, 255)) * 2).hexdigest()
        self.save_candidates()
        pictures = [{k: candidate[k] for k in approve.PICTURE} for candidate in self.rows]
        verdicts = self.root / 'verdicts.json'
        judged = [dict({k: p[k] for k in approve.IDENTITY | {'sha256'}}, verdict=v,
                       reason='Judged pixels', regions_checked='whole frame')
                  for p, v in zip(pictures, ('APPROVE', 'REJECT'))]
        raw = (json.dumps(judged) + '\n').encode()
        verdicts.write_bytes(raw)
        self.decisions = dict(by='coordinator (DEV-362, operator delegation)', target='gt710',
                              candidates=canonical_id(self.rows), boot_id='capture-1', capture_commit='a' * 40,
                              verdicts_sha256=hashlib.sha256(raw).hexdigest(), entries=pictures)
        self.save_decisions()
        rows = self.run_import(target='gt710', verdicts=verdicts)
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0], dict(original, targets=['arm64']))
        native = rows[1]
        self.assertEqual((native['targets'], native['sha256']), (['gt710'], row['sha256']))
        self.assertEqual(native['approval']['capture_run'], 'capture-1')
        self.assertEqual((self.root / native['approval']['verdicts_file']).read_bytes(), raw)

        self.run_import(target='arm64', verdicts=verdicts, good=False)
        self.decisions['boot_id'] = 'other-boot'
        self.save_decisions()
        self.run_import(target='gt710', verdicts=verdicts, good=False)
        self.decisions['boot_id'] = 'capture-1'
        for changed in ([dict(judged[0], sha256='f' * 64), judged[1]], judged[1:]):
            verdicts.write_text(json.dumps(changed))
            self.decisions['verdicts_sha256'] = hashlib.sha256(verdicts.read_bytes()).hexdigest()
            self.save_decisions()
            self.run_import(target='gt710', verdicts=verdicts, good=False)

    def test_gt710_large_target_replaces_unpaged_intent_only_after_all_pages_pass(self):
        old = self.rows[0]
        old.update(case='readback/large-target', checkpoint='intent', mode='2560x1600', binding='2560x1600')
        pixels = bytes((3, 2, 1, 255)) * (2560 * 1600)
        old['sha256'] = hashlib.sha256(pixels).hexdigest()
        Image.new('RGB', (2560, 1600), (1, 2, 3)).save(self.pictures / old['png'])
        self.rows = [old]
        self.save_candidates()
        self.decisions.update(candidates=canonical_id(self.rows), entries=[dict(
            {k: old[k] for k in approve.PICTURE}, verdict='approve', decided_at='2026-11-02T00:00:00Z')])
        self.save_decisions()
        original = self.run_import()[0]
        self.table.write_text(json.dumps({'version': 2, 'entries': [dict(original, targets=['arm64', 'gt710'])]}))

        pixels = bytes((3, 2, 1, 255)) * (1280 * 1024)
        digest = hashlib.sha256(pixels).hexdigest()
        Image.new('RGB', (1280, 1024), (1, 2, 3)).save(self.pictures / 'page.png')
        self.rows = [dict(old, checkpoint=f'intent-p{i}', sha256=digest, png='page.png',
                          mode='1280x1024', binding='1280x1024') for i in range(1, 5)]
        self.save_candidates()
        pictures = [{k: row[k] for k in approve.PICTURE} for row in self.rows]
        judged = [dict({k: p[k] for k in approve.IDENTITY | {'sha256'}}, verdict='APPROVE',
                       reason='Lossless projection matches', regions_checked='whole frame') for p in pictures]
        verdicts = self.root / 'verdicts.json'
        self.decisions = dict(by='coordinator (DEV-362, operator delegation)', target='gt710',
                              candidates=canonical_id(self.rows), boot_id='capture-1', capture_commit='a' * 40)
        for count in (3, 4):
            verdicts.write_text(json.dumps(judged[:count]))
            self.decisions.update(entries=pictures[:count],
                                  verdicts_sha256=hashlib.sha256(verdicts.read_bytes()).hexdigest())
            self.save_decisions()
            rows = self.run_import(target='gt710', verdicts=verdicts)
            self.assertEqual(rows[0], dict(original, targets=['arm64', 'gt710'] if count == 3 else ['arm64']))
            self.assertEqual([r['checkpoint'] for r in rows[1:]], [f'intent-p{i}' for i in range(1, count + 1)])

    def test_coordinator_import_binds_original_pixel_proof_to_the_native_mode_and_boot(self):
        verdicts = self.root / 'verdicts.json'
        row = self.rows[0]
        self.rows = [row]
        for ruling, width, height in (('DEV-365', 2560, 2048), ('DEV-364', 1024, 768), ('DEV-364', 2560, 2048)):
            with self.subTest(ruling=ruling, mode=(width, height)):
                self.table.write_text('{"version":2,"entries":[]}\n')
                mode = f'{width}x{height}'
                row.update(mode=mode, binding=mode, sha256=hashlib.sha256(
                    bytes((3, 2, 1, 255)) * (width * height)).hexdigest())
                Image.new('RGB', (width, height), (1, 2, 3)).save(self.pictures / row['png'])
                self.save_candidates()
                proof = dict(boot_id='capture-1', cand_size=[width, height], case_result='pass',
                             cand_sha_ok=True, arm_sha_ok=True, proof='end-overlap')
                judged = dict({k: row[k] for k in approve.IDENTITY | {'sha256'}}, verdict='APPROVE',
                              reason='Pixel overlap and margins match', proof=proof)
                self.decisions = dict(by=f'coordinator ({ruling}, operator delegation)', target='gt710',
                                      candidates=canonical_id(self.rows), boot_id='capture-1',
                                      capture_commit='a' * 40,
                                      entries=[{k: row[k] for k in approve.PICTURE}])

                def save_verdict(verdict):
                    raw = (json.dumps([verdict], indent=2) + '\n').encode()
                    verdicts.write_bytes(raw)
                    self.decisions['verdicts_sha256'] = hashlib.sha256(raw).hexdigest()
                    self.save_decisions()
                    return raw

                raw = save_verdict(judged)
                reference, = self.run_import(target='gt710', verdicts=verdicts)
                self.assertEqual(reference['sha256'], row['sha256'])
                self.assertEqual(reference['approval']['by'], self.decisions['by'])
                self.assertEqual((self.root / reference['approval']['verdicts_file']).read_bytes(), raw)
                for changed in (dict(proof, boot_id='wrong-boot'), dict(proof, cand_size=[2, 1]),
                                dict(proof, case_result='fail'), dict(proof, cand_sha_ok=False)):
                    save_verdict(dict(judged, proof=changed))
                    self.run_import(target='gt710', verdicts=verdicts, good=False)

        row.update(mode='2048x2560', binding='2048x2560')
        Image.new('RGB', (2048, 2560), (1, 2, 3)).save(self.pictures / row['png'])
        self.save_candidates()
        self.decisions.update(candidates=canonical_id(self.rows), entries=[{k: row[k] for k in approve.PICTURE}])
        save_verdict(dict(judged, proof=dict(proof, cand_size=[2048, 2560])))
        self.run_import(target='gt710', verdicts=verdicts, good=False)

    def test_documentation_preserves_candidate_identity(self):
        original = canonical_id(self.rows)
        for patch in ({'expect': 'A blue rectangle.'}, {'expectCommit': 'b' * 40},
                      {'expect': 'A blue rectangle.', 'expectCommit': 'b' * 40}):
            rows = copy.deepcopy(self.rows)
            rows[0].update(patch)
            self.manifest.write_text(json.dumps({'version': 1, 'candidates_id': original, 'rows': rows}))
            self.assertEqual(approve.candidates(self.manifest)[0], original)
            self.assertEqual(approve.candidates_id(rows), original)
        self.run_import()  # Existing operator decisions still import with documentation attached.
        for field, value in [('sha256', 'e' * 64), ('mode', '1x2'), ('case', 'draw/changed')]:
            with self.subTest(field=field):
                rows = copy.deepcopy(self.rows)
                rows[0][field] = value
                self.assertNotEqual(approve.candidates_id(rows), original)
                self.manifest.write_text(json.dumps({'version': 1, 'candidates_id': original, 'rows': rows}))
                with self.assertRaisesRegex(ValueError, 'candidates id mismatch'):
                    approve.candidates(self.manifest)
        rows = copy.deepcopy(self.rows)
        rows[0]['foo'] = 'unknown'
        self.manifest.write_text(json.dumps({'version': 1, 'candidates_id': approve.candidates_id(rows), 'rows': rows}))
        with self.assertRaisesRegex(ValueError, 'missing or unknown fields'):
            approve.candidates(self.manifest)

    def test_look_marks_the_approved_rows_and_must_be_a_known_look(self):
        row = self.run_import(look='current')[0]
        self.assertEqual(row['look'], 'current')
        self.assertNotIn('look', self.run_import()[0])
        table = json.loads(self.table.read_text())
        table['entries'][0]['look'] = 'neon'
        self.table.write_text(json.dumps(table))
        self.run_import(good=False)

    def test_agent_import_preserves_evidence_and_forbids_rejection(self):
        delegation = ('can you have an agent do most of these approvals and validations? '
                      'most of these seem like they would be super easy for you to verify without my help.')
        self.decisions['by'] = 'agent'
        self.decisions['entries'] = [self.decisions['entries'][0]]
        decision = self.decisions['entries'][0]
        decision.update(evidence='Synthetic pixel check passes; independent review agrees.',
                        delegation=delegation)
        self.save_decisions()
        row = self.run_import()[0]
        self.assertEqual(row['approval']['by'], 'agent')
        for field in ('evidence', 'delegation'):
            self.assertEqual(row['approval'][field], decision[field])
        for field, value in [('evidence', ''), ('evidence', '  '), ('evidence', False),
                             ('delegation', ''), ('delegation', 'Delegated'),
                             ('verdict', 'reject')]:
            with self.subTest(field=field, value=value):
                original = decision[field]
                decision[field] = value
                self.save_decisions()
                self.run_import(good=False)
                decision[field] = original
        for field in ('evidence', 'delegation'):
            value = decision.pop(field)
            self.save_decisions()
            self.run_import(good=False)
            decision[field] = value

    def test_approve_reject_and_append_only_evidence(self):
        rows = self.run_import()
        self.assertEqual([r['case'] for r in rows], ['draw/picture-0'])
        self.assertEqual(rows[0]['approval']['capture_run'], 'capture-1')
        evidence = self.root / rows[0]['approval']['file']
        self.assertEqual(evidence.read_bytes(), self.approval.read_bytes())
        self.run_import()  # Idempotent import keeps the same evidence and table rows.
        self.assertEqual(len(list((self.root / 'approvals').glob('*.json'))), 1)
        previous = evidence.read_bytes()
        self.decisions['entries'][0]['reason'] = 'Reviewed again'
        self.save_decisions()
        rows = self.run_import()
        self.assertEqual(evidence.read_bytes(), previous)
        self.assertNotEqual(self.root / rows[0]['approval']['file'], evidence)

    def test_refuse_unapproved_or_non_candidate_decisions(self):
        original = copy.deepcopy(self.decisions)
        for field, value in [('candidates', 'f' * 64), ('by', 'agent')]:
            with self.subTest(field=field):
                self.decisions = copy.deepcopy(original)
                self.decisions[field] = value
                self.save_decisions()
                self.run_import(good=False)
        for patch in ({'sha256': 'e' * 64}, {'case': 'draw/absent'}, {'mode': '1x2'},
                      {'verdict': True}, {'verdict': 'approved'}, {'decided_at': 'yesterday'},
                      {'decided_at': '2026-11-02T08:00:00'}, {'unknown': 1}):
            with self.subTest(patch=patch):
                self.decisions = copy.deepcopy(original)
                self.decisions['entries'][0].update(patch)
                self.save_decisions()
                self.run_import(good=False)
        for field in ('by',):
            self.decisions = copy.deepcopy(original)
            del self.decisions[field]
            self.save_decisions()
            self.run_import(good=False)
        self.decisions = copy.deepcopy(original)
        del self.decisions['entries'][0]['decided_at']
        self.save_decisions()
        self.run_import(good=False)
        self.decisions = copy.deepcopy(original)
        self.decisions['entries'][1]['reason'] = ''
        self.save_decisions()
        self.run_import(good=False)
        self.decisions = copy.deepcopy(original)
        self.decisions['entries'].append(copy.deepcopy(original['entries'][0]))
        self.save_decisions()
        self.run_import(good=False)
        self.approval.write_text(self.approval.read_text().replace('"by": "operator"',
                                  '"by": "agent", "by": "operator"'))
        self.run_import(good=False)

    def test_reject_revokes_approved_picture_and_preserves_decision_bytes(self):
        self.run_import()
        directory, _ = self.native_fixture()
        self.run_import(native=directory)
        original = {p.name: p.read_bytes() for p in (self.root / 'approvals').glob('*.json')}
        decision = self.decisions['entries'][0]
        decision.update(verdict='reject', reason='Wrong picture after review')
        self.decisions['entries'] = [decision]
        self.save_decisions()
        self.assertEqual(self.run_import(), [])
        saved = {p.name: p.read_bytes() for p in (self.root / 'approvals').glob('*.json')}
        self.assertEqual(len(saved), 2)
        self.assertTrue(original.items() <= saved.items())
        self.assertIn(self.approval.read_bytes(), saved.values())

    def test_rejection_only_import_keeps_evidence_without_an_approved_row(self):
        self.decisions['entries'] = [self.decisions['entries'][1]]
        self.save_decisions()
        self.assertEqual(self.run_import(), [])
        saved = list((self.root / 'approvals').glob('*.json'))
        self.assertEqual(len(saved), 1)
        self.assertEqual(saved[0].read_bytes(), self.approval.read_bytes())

    def test_rejecting_another_picture_does_not_revoke_the_approved_digest(self):
        approved = self.run_import()[0]
        self.rows[0]['sha256'] = self.rows[1]['sha256']
        self.rows[0]['png'] = self.rows[1]['png']
        self.save_candidates()
        self.decisions['candidates'] = canonical_id(self.rows)
        decision = self.decisions['entries'][0]
        decision.update(sha256=self.rows[0]['sha256'], verdict='reject', reason='Different picture')
        self.decisions['entries'] = [decision]
        self.save_decisions()
        self.assertEqual(self.run_import(), [approved])

    def test_refuse_tampered_candidates_or_pixels(self):
        Image.new('RGB', (2, 1), (9, 8, 7)).save(self.pictures / '00000.png')
        self.run_import(good=False)
        Image.new('RGB', (2, 1), (1, 2, 3)).save(self.pictures / '00000.png')
        self.rows[0]['intent'] = 'Tampered manifest'
        self.manifest.write_text(json.dumps({'version': 1, 'candidates_id': self.decisions['candidates'],
                                             'rows': self.rows}))
        self.run_import(good=False)
        self.rows[0]['png'] = '../outside.png'
        self.save_candidates()
        self.decisions['candidates'] = canonical_id(self.rows)
        self.save_decisions()
        self.run_import(good=False)

    def test_replacement_discards_native_rows_for_old_picture(self):
        self.run_import()
        directory, evidence = self.native_fixture()
        self.run_import(native=directory)
        Image.new('RGB', (2, 1), (7, 8, 9)).save(self.pictures / '00000.png')
        self.rows[0]['sha256'] = hashlib.sha256(bytes((9, 8, 7, 255)) * 2).hexdigest()
        self.save_candidates()
        self.decisions['candidates'] = canonical_id(self.rows)
        self.decisions['entries'][0]['sha256'] = self.rows[0]['sha256']
        self.save_decisions()
        rows = self.run_import()
        self.assertNotIn('native', rows[0])
        self.assertEqual(len(list((self.root / 'approvals').glob('*.json'))), 2)

    def native_fixture(self):
        directory = self.root / 'native'
        directory.mkdir()
        run = {'id': '20261102T140000Z-metal', 'platform': 'metal', 'arch': 'x86_64',
               'mode': 'suite', 'commit': 'b' * 40, 'evidenceEligible': True}
        (directory / 'run.json').write_text(json.dumps(run))
        row = self.rows[0]
        (directory / 'serial.txt').write_text(
            'SUITE gpu START cases=1\n'
            'SUITE gpu CASE draw/picture-0 PASS ms=1\n'
            f'SUITE gpu SCREEN draw/picture-0 end sha256={row["sha256"]} mode=2x1 binding=2x1 '
            'crc=12345678 crc2=abcdef12 raster=1280x1024 out=sor0\n')
        config = dict(mode='2x1', raster='1280x1024', viewport=[0, 112, 1280, 800],
                      out='sor0', sources=['sor0', 'rg0'], methods=[[0x404, 0], [0x4d0, 0]])
        binding = {'resource': 7, 'present_fence': 9}
        capture = {**{k: row[k] for k in ('suite', 'case', 'checkpoint')}, 'backend': 6,
                   'output_config': config, 'binding_before': binding, 'binding_after': binding,
                   'elapsed_us': 85000, 'disarmed': True, 'display_error': 0, 'status': 1,
                   'samples': [{'status': 1, 'crc': '12345678', 'crc2': 'abcdef12'} for _ in range(5)]}
        evidence = {'version': 1, 'run': run['id'], 'commit': run['commit'], 'checkpoints': [capture]}
        (directory / 'screen-crc.json').write_text(json.dumps(evidence))
        return directory, evidence

    def test_native_rejects_disagreeing_proof_modes(self):
        self.run_import()
        directory, _ = self.native_fixture()
        run_path = directory / 'run.json'
        run = json.loads(run_path.read_text())
        run['screenProof'] = True
        run_path.write_text(json.dumps(run))
        self.run_import(native=directory, good=False)
        run['screenProof'] = False
        run_path.write_text(json.dumps(run))
        serial = directory / 'serial.txt'
        serial.write_text(serial.read_text().replace('START cases=1', 'START cases=1 screen_proof=on'))
        self.run_import(native=directory, good=False)

    def test_native_refuses_unwritten_zero_crc_entries(self):
        self.run_import()
        directory, evidence = self.native_fixture()
        for sample in evidence['checkpoints'][0]['samples']:
            sample['crc'] = '00000000'
        (directory / 'screen-crc.json').write_text(json.dumps(evidence))
        serial = directory / 'serial.txt'
        serial.write_text(serial.read_text().replace('crc=12345678', 'crc=00000000'))
        self.run_import(native=directory, good=False)

    def test_native_requires_matched_parent_and_stable_capture(self):
        self.run_import()
        directory, evidence = self.native_fixture()
        original = copy.deepcopy(evidence)
        capture = evidence['checkpoints'][0]
        expected_config = hashlib.sha256(json.dumps(capture['output_config'], sort_keys=True,
                                separators=(',', ':'), ensure_ascii=False).encode()).hexdigest()
        rows = self.run_import(native=directory)
        self.assertEqual(rows[0]['native'], [dict(out='sor0', raster='1280x1024', config=expected_config,
                              crc='12345678', crc2='abcdef12', derived_from_run=evidence['run'], commit='b'*40)])
        self.run_import(native=directory)
        changes = [('status', 3), ('status', 0), ('elapsed_us', 250001), ('disarmed', False),
                   ('display_error', 1), ('backend', 4), ('samples', capture['samples'][:4]),
                   ('binding_after', {'resource': 8, 'present_fence': 9})]
        for field, value in changes:
            with self.subTest(field=field, value=value):
                bad = copy.deepcopy(original)
                bad['checkpoints'][0][field] = value
                (directory / 'screen-crc.json').write_text(json.dumps(bad))
                self.run_import(native=directory, good=False)
        for field, value in [('crc', '99999999'), ('crc2', '99999999'), ('status', 0)]:
            bad = copy.deepcopy(original)
            bad['checkpoints'][0]['samples'][2][field] = value
            (directory / 'screen-crc.json').write_text(json.dumps(bad))
            self.run_import(native=directory, good=False)
        (directory / 'screen-crc.json').write_text(json.dumps(original))
        serial = directory / 'serial.txt'
        original_serial = serial.read_text()
        for replacement in (original_serial.replace(self.rows[0]['sha256'], 'f'*64),
                            original_serial.replace('mode=2x1', 'mode=1x2'),
                            original_serial.replace('crc=12345678', 'crc=99999999'),
                            original_serial.replace('draw/picture-0', 'draw/absent'),
                            original_serial + original_serial):
            serial.write_text(replacement)
            self.run_import(native=directory, good=False)
        serial.write_text(original_serial)
        run = json.loads((directory / 'run.json').read_text())
        run['platform'] = 'qemu'
        (directory / 'run.json').write_text(json.dumps(run))
        self.run_import(native=directory, good=False)


if __name__ == '__main__':
    unittest.main()
