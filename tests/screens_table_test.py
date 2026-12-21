#!/usr/bin/env python3
"""Validate the shared screen table and its retained approval evidence."""
import json
import re
import runpy
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TABLE = ROOT / 'docs/suites/frames/screens.json'
HEX64 = re.compile(r'[0-9a-f]{64}\Z')
HEX40 = re.compile(r'[0-9a-f]{40}\Z')
HEX8 = re.compile(r'[0-9a-f]{8}\Z')
NAME = re.compile(r'[a-z0-9]+(?:-[a-z0-9]+)*\Z')
CASE = re.compile(r'[a-z0-9]+(?:-[a-z0-9]+)*/[a-z0-9]+(?:-[a-z0-9]+)*\Z')
MODE = re.compile(r'[1-9][0-9]*x[1-9][0-9]*\Z')
DELEGATION = ('can you have an agent do most of these approvals and validations? '
              'most of these seem like they would be super easy for you to verify without my help.')
COORDINATORS = ('coordinator (DEV-362, operator delegation)', 'coordinator (DEV-364, operator delegation)',
                'coordinator (DEV-365, operator delegation)')


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fields(obj, required, optional=()):
    require(type(obj) is dict, 'expected object')
    require(required <= obj.keys() and obj.keys() <= required | set(optional),
            'missing or unknown fields')


def matches(pattern, value):
    return type(value) is str and pattern.fullmatch(value) is not None


def nonempty(value):
    return type(value) is str and bool(value.strip())


def read_json(path):
    def unique(pairs):
        result = {}
        for key, value in pairs:
            require(key not in result, 'duplicate JSON field')
            result[key] = value
        return result
    try:
        return json.loads(path.read_text(encoding='utf-8'), object_pairs_hook=unique)
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise ValueError(f'{path}: {exc}') from exc


def validate(table_path):
    table = read_json(table_path)
    version = table['version']
    fields(table, {'version', 'entries'}, {'about', 'hardwareAbsent'} if version == 2 else {'about'})
    runpy.run_path(str(ROOT / 'scripts/screen-verdict.py'))['table_index'](table)
    require('about' not in table or nonempty(table['about']), 'invalid about')
    require(type(table['entries']) is list, 'entries must be an array')
    coordinator_check = None
    for row in table['entries']:
        required = {'suite', 'case', 'checkpoint', 'mode', 'sha256', 'intent', 'approval'}
        fields(row, required | ({'targets'} if version == 2 else set()), {'native', 'look'})
        require(row.get('look', 'current') in ('current', 'fixture', 'alt'), 'invalid look')
        require(matches(NAME, row['suite']) and matches(CASE, row['case']) and
                matches(NAME, row['checkpoint']), 'invalid checkpoint identity')
        require(matches(MODE, row['mode']) and matches(HEX64, row['sha256']) and
                nonempty(row['intent']), 'invalid picture fields')
        approval = row['approval']
        require(type(approval) is dict, 'expected approval object')
        required = {'by', 'file', 'candidates', 'capture_run', 'capture_commit'}
        if approval.get('by') == 'agent':
            required |= {'evidence', 'delegation'}
        if approval.get('by') in COORDINATORS:
            required |= {'verdicts_file'}
        fields(approval, required)
        require(approval['by'] in ('operator', 'agent', *COORDINATORS), 'invalid approval author')
        require(matches(HEX64, approval['candidates']) and nonempty(approval['capture_run']) and
                matches(HEX40, approval['capture_commit']), 'invalid approval metadata')
        filename = approval['file']
        require(type(filename) is str and re.fullmatch(r'approvals/[a-zA-Z0-9][a-zA-Z0-9._-]*\.json', filename) is not None,
                'invalid approval path')
        approval_dir = (table_path.parent / 'approvals').resolve()
        path = table_path.parent / filename
        require(path.resolve().parent == approval_dir and path.is_file(), 'missing approval file')
        evidence = read_json(path)
        require(type(evidence) is dict and evidence.get('candidates') == approval['candidates'] and
                type(evidence.get('entries')) is list, 'approval candidates mismatch or missing entries')
        if approval['by'] in COORDINATORS:
            if coordinator_check is None:
                coordinator_check = runpy.run_path(str(ROOT / 'scripts/screens/approve.py'))['coordinator_reference']
            name = approval['verdicts_file']
            require(type(name) is str and re.fullmatch(r'approvals/verdicts-[0-9a-f]{64}\.json', name),
                    'invalid verdict file path')
            verdict_path = table_path.parent / name
            require(verdict_path.resolve().parent == approval_dir and verdict_path.is_file(), 'missing verdict file')
            coordinator_check(row, approval, evidence, verdict_path.read_bytes())
        elif approval['by'] == 'agent':
            require(nonempty(approval['evidence']) and approval['delegation'] == DELEGATION,
                    'agent requires evidence and G29 delegation')
            require(evidence.get('by') in ('agent', 'operator'), 'agent attribution mismatch')
            for decision in evidence['entries']:
                require(type(decision) is dict, 'invalid decision')
                author = decision.get('by', evidence['by'])
                require(author in ('agent', 'operator'), 'invalid decision author')
                if author == 'agent':
                    require(decision.get('verdict') == 'approve' and
                            nonempty(decision.get('evidence')) and decision.get('delegation') == DELEGATION,
                            'agent decision must approve with evidence and delegation')
            require(any(all(item.get(k) == row[k] for k in
                        ('suite', 'case', 'checkpoint', 'mode', 'sha256')) and
                        item.get('by', evidence['by']) == 'agent' and
                        all(item.get(k) == approval[k] for k in ('evidence', 'delegation'))
                        for item in evidence['entries']), 'agent evidence mismatch')
        else:
            require(any(type(item) is dict and item.get('by', evidence.get('by', 'operator')) == 'operator' and
                        all(item.get(k) == row[k] for k in ('suite', 'case', 'checkpoint', 'sha256'))
                        for item in evidence['entries']), 'operator attribution mismatch')
        if approval['by'] not in COORDINATORS:
            require(any(type(item) is dict and all(item.get(k) == row[k] for k in
                        ('suite', 'case', 'checkpoint', 'sha256')) and item.get('verdict') == 'approve'
                        for item in evidence['entries']), 'digest not approved')
        native = row.get('native', [])
        require(type(native) is list, 'native must be an array')
        native_keys = set()
        for item in native:
            fields(item, {'out', 'raster', 'config', 'crc', 'derived_from_run', 'commit'}, {'crc2', 'backend', 'secondary_absent'})
            absent = item.get('crc2') == 'none'
            require((type(item.get('backend')) is int and item['backend'] == 6 and
                     item.get('secondary_absent') == 'gk208-rg-no-words-u13') if absent else
                    'secondary_absent' not in item and ('backend' not in item or
                    (type(item['backend']) is int and item['backend'] == 6)), 'invalid secondary absence')
            require(type(item['out']) is str and re.fullmatch(r'sor[0-9]+', item['out']) is not None and
                    matches(MODE, item['raster']) and matches(HEX64, item['config']) and
                    matches(HEX8, item['crc']) and item['crc'] != '00000000' and
                    ('crc2' not in item or absent or (matches(HEX8, item['crc2']) and item['crc2'] != '00000000')) and
                    nonempty(item['derived_from_run']) and matches(HEX40, item['commit']), 'invalid native row')
            native_key = (item['out'], item['raster'], item['config'])
            require(native_key not in native_keys, 'duplicate native configuration')
            native_keys.add(native_key)


class ScreensTableTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = Path(self.tmp.name)
        (self.dir / 'approvals').mkdir()
        self.path = self.dir / 'screens.json'
        self.digest = 'a' * 64
        self.candidates = 'b' * 64
        self.row = {'suite': 'gpu', 'case': 'present/example', 'checkpoint': 'end',
                    'mode': '2560x1600', 'sha256': self.digest, 'intent': 'Example',
                    'approval': {'by': 'operator', 'file': 'approvals/one.json',
                                 'candidates': self.candidates, 'capture_run': 'run',
                                 'capture_commit': 'c' * 40}}
        self.evidence = {'candidates': self.candidates, 'entries': [
            {'suite': 'gpu', 'case': 'present/example', 'checkpoint': 'end',
             'sha256': self.digest, 'verdict': 'approve'}]}

    def write(self, entries):
        self.path.write_text(json.dumps({'version': 1, 'entries': entries}))

    def approve(self):
        (self.dir / 'approvals/one.json').write_text(json.dumps(self.evidence))

    def test_empty_and_approved(self):
        self.write([])
        validate(self.path)
        self.approve()
        self.write([self.row])
        validate(self.path)

    def test_missing_or_inconsistent_approval(self):
        self.write([self.row])
        with self.assertRaises(ValueError):
            validate(self.path)
        self.evidence['entries'][0]['sha256'] = 'd' * 64
        self.approve()
        with self.assertRaises(ValueError):
            validate(self.path)
        self.evidence['entries'][0]['sha256'] = self.digest
        self.evidence['candidates'] = 'e' * 64
        self.approve()
        with self.assertRaises(ValueError):
            validate(self.path)

    def test_operator_and_strict_fields(self):
        self.approve()
        self.row['approval']['by'] = 'agent'
        self.write([self.row])
        with self.assertRaises(ValueError):
            validate(self.path)
        self.row['approval']['by'] = 'operator'
        self.row['extra'] = True
        self.write([self.row])
        with self.assertRaises(ValueError):
            validate(self.path)

    def agent_fixture(self):
        delegation = ('can you have an agent do most of these approvals and validations? '
                      'most of these seem like they would be super easy for you to verify without my help.')
        self.row['approval'].update(by='agent', evidence='Pixels pass; Opus sample agrees.',
                                    delegation=delegation)
        self.evidence['by'] = 'agent'
        self.evidence['entries'][0].update(mode=self.row['mode'],
            decided_at='2026-11-02T15:00:00-05:00', evidence=self.row['approval']['evidence'],
            delegation=delegation)

    def test_agent_approval_requires_matching_evidence_and_delegation(self):
        self.agent_fixture()
        self.approve()
        self.write([self.row])
        validate(self.path)
        for field, value in [('evidence', ''), ('evidence', '   '), ('evidence', 3),
                             ('delegation', ''), ('delegation', 'Someone delegated this.')]:
            with self.subTest(field=field, value=value):
                original = self.row['approval'][field]
                self.row['approval'][field] = value
                self.write([self.row])
                with self.assertRaises(ValueError):
                    validate(self.path)
                self.row['approval'][field] = original
        self.write([self.row])
        self.evidence['entries'][0]['evidence'] = 'Different checks'
        self.approve()
        with self.assertRaises(ValueError):
            validate(self.path)

    def test_agent_cannot_reject_or_borrow_operator_evidence(self):
        self.agent_fixture()
        self.write([self.row])
        for change in ('reject', 'operator'):
            if change == 'reject':
                self.evidence['entries'][0]['verdict'] = 'reject'
            else:
                self.evidence['entries'][0]['verdict'] = 'approve'
                self.evidence['by'] = 'operator'
            self.approve()
            with self.assertRaises(ValueError):
                validate(self.path)

    def test_native_requires_approved_parent(self):
        self.row['native'] = [{'out': 'sor0', 'raster': '1280x1024', 'config': 'f' * 64,
                               'crc': '12345678', 'crc2': 'abcdef12',
                               'derived_from_run': 'run', 'commit': 'c' * 40}]
        self.approve()
        self.write([self.row])
        validate(self.path)
        self.evidence['entries'][0]['verdict'] = 'reject'
        self.approve()
        with self.assertRaises(ValueError):
            validate(self.path)

    def test_repository_table(self):
        validate(TABLE)


if __name__ == '__main__':
    unittest.main()
