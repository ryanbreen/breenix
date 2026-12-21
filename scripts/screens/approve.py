#!/usr/bin/env python3
"""Import screen decisions or derive native rows from a stopped run.

See README.md for the approval export and screen-crc.json evidence formats.
PNG verification uses Pillow; no guest code or display access is involved.
"""
import argparse
from datetime import datetime
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import runpy
import sys
import tempfile

from PIL import Image

ROOT = Path(__file__).resolve().parents[2]
SCREEN_TABLE = runpy.run_path(str(ROOT / 'scripts/screen-verdict.py'))
HEX64 = r'[0-9a-f]{64}'
HEX40 = r'[0-9a-f]{40}'
HEX8 = r'[0-9a-f]{8}'
NAME = r'[a-z0-9]+(?:-[a-z0-9]+)*'
MODE = r'[1-9][0-9]*x[1-9][0-9]*'
IDENTITY = {'suite', 'case', 'checkpoint'}
PICTURE = IDENTITY | {'mode', 'sha256'}
DELEGATION = ('can you have an agent do most of these approvals and validations? '
              'most of these seem like they would be super easy for you to verify without my help.')
DEV362 = 'coordinator (DEV-362, operator delegation)'
DEV364 = 'coordinator (DEV-364, operator delegation)'
DEV365 = 'coordinator (DEV-365, operator delegation)'
PROOF_COORDINATORS = (DEV364, DEV365)
COORDINATORS = (DEV362, *PROOF_COORDINATORS)
# The desktop's looks (bwm's look.rs and libbui's theme.rs), for pictures approved in one look.
LOOKS = ('current', 'fixture', 'alt')


def agent_evidence(row):
    require(nonempty(row.get('evidence')) and row.get('delegation') == DELEGATION,
            'agent requires nonempty evidence and the G29 delegation sentence')


def require(ok, message):
    if not ok:
        raise ValueError(message)


def matches(pattern, value):
    return type(value) is str and re.fullmatch(pattern, value) is not None


def fields(obj, required, optional=()):
    require(type(obj) is dict and required <= obj.keys() <= required | set(optional),
            'missing or unknown fields')


def nonempty(value):
    return type(value) is str and bool(value.strip())


def uint(value, positive=False):
    return type(value) is int and int(positive) <= value <= 0xffffffff


def parse_json(data):
    def unique(pairs):
        obj = {}
        for key, value in pairs:
            require(key not in obj, 'duplicate JSON field')
            obj[key] = value
        return obj
    return json.loads(data, object_pairs_hook=unique)


def read_json(path):
    return parse_json(path.read_text(encoding='utf-8'))


def digest(obj):
    return hashlib.sha256(json.dumps(obj, sort_keys=True, separators=(',', ':'),
                                     ensure_ascii=False, allow_nan=False).encode()).hexdigest()


def candidates_id(rows):
    evidence = [{k: v for k, v in row.items() if k not in ('expect', 'expectCommit')} for row in rows]
    return digest({'version': 1, 'rows': evidence})


def identity(row):
    require(matches(NAME, row['suite']) and matches(f'{NAME}/{NAME}', row['case']) and
            matches(NAME, row['checkpoint']), 'invalid checkpoint identity')
    return tuple(row[k] for k in ('suite', 'case', 'checkpoint'))


def picture(row):
    key = identity(row)
    require(matches(MODE, row['mode']) and matches(HEX64, row['sha256']), 'invalid picture fields')
    return key


def indexed(rows, check):
    require(type(rows) is list, 'expected array')
    result = {}
    for row in rows:
        key = check(row)
        require(key not in result, 'duplicate checkpoint')
        result[key] = row
    return result


def approval_author(doc, row):
    author = row.get('by', doc['by'])
    require(author in ('operator', 'agent') and (doc['by'] != 'agent' or author == 'agent'),
            'invalid decision author')
    return author


def decision_time(stamp):
    require(matches(r'\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})', stamp),
            'decision time must be timezone-qualified ISO 8601')
    require(datetime.fromisoformat(stamp.replace('Z', '+00:00')).utcoffset() is not None,
            'missing decision timezone')


def approval_export(doc):
    fields(doc, {'candidates', 'by', 'entries'}, {'non_decisions'})
    require(matches(HEX64, doc['candidates']) and doc['by'] in ('operator', 'agent'),
            'approval must name candidates and be by operator or agent')

    def decision(row):
        author = approval_author(doc, row)
        required = PICTURE | {'verdict', 'decided_at'}
        if author == 'agent':
            required |= {'evidence', 'delegation'}
        fields(row, required, {'reason', 'by'})
        if author == 'agent':
            agent_evidence(row)
            require(row['verdict'] == 'approve', 'agent may only approve')
        key = picture(row)
        require(row['verdict'] in ('approve', 'reject'), 'invalid verdict')
        require('reason' not in row or type(row['reason']) is str, 'invalid reason')
        require(row['verdict'] != 'reject' or nonempty(row.get('reason')), 'reject requires reason')
        decision_time(row['decided_at'])
        return key

    def non_decision(row):
        fields(row, PICTURE | {'state', 'issue', 'reason', 'marked_at'})
        key = picture(row)
        require(row['state'] == 'investigating' and nonempty(row['issue']) and nonempty(row['reason']),
                'invalid non-decision')
        decision_time(row['marked_at'])
        return key

    decisions = indexed(doc['entries'], decision)
    marks = indexed(doc.get('non_decisions', []), non_decision)
    require(not decisions.keys() & marks.keys(), 'checkpoint both decided and marked')
    return decisions


def coordinator_export(doc, raw_verdicts):
    fields(doc, {'by', 'target', 'candidates', 'boot_id', 'capture_commit', 'verdicts_sha256', 'entries'})
    require(doc['by'] in COORDINATORS and doc['target'] == 'gt710' and
            matches(HEX64, doc['candidates']) and nonempty(doc['boot_id']) and
            matches(HEX40, doc['capture_commit']), 'invalid coordinator decision metadata')
    require(hashlib.sha256(raw_verdicts).hexdigest() == doc['verdicts_sha256'], 'judge verdict file digest mismatch')
    structured_proof = doc['by'] in PROOF_COORDINATORS

    def judged_picture(row):
        evidence_field = 'proof' if structured_proof else 'regions_checked'
        fields(row, IDENTITY | {'sha256', 'verdict', 'reason', evidence_field})
        require(matches(HEX64, row['sha256']) and row['verdict'] in ('APPROVE', 'REJECT') and
                nonempty(row['reason']), 'invalid judge verdict')
        if structured_proof:
            proof = row['proof']
            require(type(proof) is dict and proof.get('boot_id') == doc['boot_id'] and
                    nonempty(proof.get('proof')), 'invalid judge proof or boot')
            if row['verdict'] == 'APPROVE':
                require(proof.get('case_result') == 'pass' and proof.get('cand_sha_ok') is True and
                        proof.get('arm_sha_ok') is True, 'approval requires passing case and verified pictures')
        else:
            require(nonempty(row['regions_checked']), 'invalid judge verdict')
        return identity(row)

    def decided_picture(row):
        fields(row, PICTURE)
        return picture(row)

    judged = indexed(parse_json(raw_verdicts.decode('utf-8')), judged_picture)
    decisions = indexed(doc['entries'], decided_picture)
    require(decisions.keys() == judged.keys(), 'coordinator decisions differ from judged checkpoints')
    for key, row in decisions.items():
        require(row['sha256'] == judged[key]['sha256'], 'coordinator decision digest differs from judge verdict')
        if structured_proof:
            size = judged[key]['proof'].get('cand_size')
            require(type(size) is list and all(uint(n, positive=True) for n in size) and
                    size == list(map(int, row['mode'].split('x'))), 'decision mode differs from judge proof')
    return {key: dict(row, verdict=judged[key]['verdict'].lower()) for key, row in decisions.items()}


def coordinator_reference(row, approval, evidence, raw_verdicts):
    decision = coordinator_export(evidence, raw_verdicts).get(identity(row))
    require(row.get('targets') == ['gt710'] and evidence['by'] == approval['by'] and
            evidence['boot_id'] == approval['capture_run'] and
            evidence['capture_commit'] == approval['capture_commit'] and
            approval['verdicts_file'] == f"approvals/verdicts-{evidence['verdicts_sha256']}.json" and
            decision is not None and decision['verdict'] == 'approve' and
            all(decision[k] == row[k] for k in PICTURE), 'coordinator reference differs from judged capture')


def candidates(path, *, r240_gpu_modes=False):
    doc = read_json(path)
    fields(doc, {'version', 'candidates_id', 'rows'})
    require(type(doc['version']) is int and doc['version'] == 1, 'invalid candidates version')
    require(matches(HEX64, doc['candidates_id']) and
            candidates_id(doc['rows']) == doc['candidates_id'], 'candidates id mismatch')

    def candidate(row):
        fields(row, PICTURE | {'title', 'contract_section', 'binding', 'boot_id', 'commit', 'intent', 'png'},
               {'expect', 'expectCommit'})
        key = picture(row)
        require('expect' not in row or nonempty(row['expect']) and len(row['expect']) <= 300,
                'invalid expected-picture documentation')
        require('expectCommit' not in row or matches(HEX40, row['expectCommit']),
                'invalid documentation commit')
        require(all(nonempty(row[k]) for k in ('title', 'contract_section', 'boot_id', 'intent')) and
                matches(HEX40, row['commit']), 'invalid capture metadata')
        require(matches(MODE, row['binding']), 'invalid binding')
        w, h = map(int, row['mode'].split('x'))
        bw, bh = map(int, row['binding'].split('x'))
        if r240_gpu_modes:
            # The R240 GPU catalogue includes a native 2560x2048 scanout.
            modes = SCREEN_TABLE['intent_layout']()['R240_GPU_MODES']
            valid_size = row['suite'] == 'gpu' and any((w, h) == (mw, mh) for mw, mh, _ in modes)
        else:
            valid_size = w * h <= 2560 * 1600
        require(bw >= w and bh >= h and valid_size, 'invalid picture dimensions')
        name = row['png']
        require(matches(r'[a-zA-Z0-9][a-zA-Z0-9._-]*\.png', name), 'invalid PNG path')
        png = path.parent / name
        require(png.resolve().parent == path.parent.resolve(), 'PNG escapes candidates directory')
        with Image.open(png) as image:
            require(image.format == 'PNG' and image.size == (w, h) and image.mode == 'RGB',
                    'expected opaque RGB PNG at candidate mode')
            # Pillow emits RGB; the shared digest hashes BGRX with X forced to FF.
            pixels = image.tobytes('raw', 'BGRX')
            canonical = bytearray(pixels)
            canonical[3::4] = b'\xff' * (w * h)
            require(hashlib.sha256(canonical).hexdigest() == row['sha256'], 'PNG pixel digest mismatch')
        return key
    return doc['candidates_id'], indexed(doc['rows'], candidate)


def native_row(row):
    fields(row, {'out', 'raster', 'config', 'crc', 'derived_from_run', 'commit'},
           {'crc2', 'backend', 'secondary_absent'})
    absent = row.get('crc2') == 'none'
    require((row.get('backend') == 6 and type(row['backend']) is int and
             row.get('secondary_absent') == 'gk208-rg-no-words-u13') if absent else
            'secondary_absent' not in row and ('backend' not in row or
             (type(row['backend']) is int and row['backend'] == 6)), 'invalid native secondary absence')
    require(matches(r'sor[0-9]+', row['out']) and matches(MODE, row['raster']) and
            matches(HEX64, row['config']) and matches(HEX8, row['crc']) and row['crc'] != '00000000' and
            ('crc2' not in row or absent or (matches(HEX8, row['crc2']) and row['crc2'] != '00000000')) and
            nonempty(row['derived_from_run']) and matches(HEX40, row['commit']), 'invalid native row')
    return row['out'], row['raster'], row['config']


def validate_table(table, path, pending=None, pending_verdicts=None):
    """Validate preserved rows and saved evidence before mutating the table."""
    version = table['version']
    fields(table, {'version', 'entries'}, {'about', 'hardwareAbsent'} if version == 2 else {'about'})
    require('about' not in table or nonempty(table['about']), 'invalid about')
    verdicts = dict(pending_verdicts or {})

    def entry(row):
        required = PICTURE | {'intent', 'approval'}
        fields(row, required | ({'targets'} if version == 2 else set()), {'native', 'look'})
        key = picture(row)
        require(nonempty(row['intent']), 'invalid intent')
        require('look' not in row or row['look'] in LOOKS, 'invalid look')
        a = row['approval']
        require(type(a) is dict, 'expected approval object')
        required = {'by', 'file', 'candidates', 'capture_run', 'capture_commit'}
        if a.get('by') == 'agent':
            required |= {'evidence', 'delegation'}
            agent_evidence(a)
        if a.get('by') in COORDINATORS:
            required |= {'verdicts_file'}
        fields(a, required)
        require(a['by'] in ('operator', 'agent', *COORDINATORS) and matches(HEX64, a['candidates']) and
                nonempty(a['capture_run']) and matches(HEX40, a['capture_commit']), 'invalid approval metadata')
        require(matches(r'approvals/[a-zA-Z0-9][a-zA-Z0-9._-]*\.json', a['file']), 'invalid approval path')
        evidence_path = path.parent / a['file']
        require(evidence_path.resolve().parent == (path.parent / 'approvals').resolve(),
                'approval path escapes directory')
        evidence = pending[a['file']] if pending and a['file'] in pending else read_json(evidence_path)
        require(type(evidence) is dict and evidence.get('candidates') == a['candidates'] and
                type(evidence.get('entries')) is list, 'approval candidates mismatch')
        if a['by'] in COORDINATORS:
            name = a['verdicts_file']
            require(matches(rf'approvals/verdicts-{HEX64}\.json', name), 'invalid verdict file path')
            verdict_path = path.parent / name
            require(verdict_path.resolve().parent == (path.parent / 'approvals').resolve(),
                    'verdict path escapes directory')
            if name not in verdicts:
                verdicts[name] = verdict_path.read_bytes()
            coordinator_reference(row, a, evidence, verdicts[name])
        else:
            approved = approval_export(evidence).get(key)
            require(approved is not None and approval_author(evidence, approved) == a['by'] and
                    approved['sha256'] == row['sha256'] and approved['verdict'] == 'approve', 'digest not approved')
            if a['by'] == 'agent':
                require(all(approved[k] == row[k] for k in PICTURE) and
                        all(approved[k] == a[k] for k in ('evidence', 'delegation')),
                        'agent verification evidence mismatch')
        require(type(row.get('native', [])) is list, 'invalid native array')
        keys = [native_row(item) for item in row.get('native', [])]
        require(len(set(keys)) == len(keys), 'duplicate native configuration')
        return key
    require(type(table['entries']) is list, 'entries must be an array')
    for row in table['entries']:
        entry(row)
    return SCREEN_TABLE['table_index'](table)


def import_decisions(table, path, manifest, approval, target=None, verdicts=None, look=None):
    require((table['version'] == 1 and target is None) or (table['version'] == 2 and target in ('arm64', 'gt710')),
            'version 2 requires an explicit target')
    coordinator = target == 'gt710'
    require(coordinator == (verdicts is not None), '--target gt710 and --verdicts must be supplied together')
    # Preserve exactly the bytes read here, rather than reserializing the decisions.
    raw = approval.read_bytes()
    doc = parse_json(raw.decode('utf-8'))
    verdict_files = {}
    if coordinator:
        verdict_bytes = verdicts.read_bytes()
        decisions = coordinator_export(doc, verdict_bytes)
        verdict_file = f"approvals/verdicts-{doc['verdicts_sha256']}.json"
        verdict_files[verdict_file] = verdict_bytes
    else:
        decisions = approval_export(doc)
    candidate_id, rows = candidates(manifest, r240_gpu_modes=doc['by'] in PROOF_COORDINATORS)
    require(doc['candidates'] == candidate_id, 'approval candidates mismatch')
    entries, absent = validate_table(table, path)
    for mark in doc.get('non_decisions', []):
        require(identity(mark) in rows and all(mark[k] == rows[identity(mark)][k] for k in PICTURE),
                'non-decision is not in candidates')
    for key, decision in decisions.items():
        require(key in rows and all(decision[k] == rows[key][k] for k in PICTURE),
                'decision is not in candidates')
        if coordinator:
            require(rows[key]['boot_id'] == doc['boot_id'] and rows[key]['commit'] == doc['capture_commit'],
                    'candidate is not from the judged boot')
    filename = f'approvals/approval-{hashlib.sha256(raw).hexdigest()}.json'
    for key, decision in decisions.items():
        reference_key = (target, *key)
        require(reference_key not in absent, 'decision names a hardware-absent checkpoint')
        if decision['verdict'] != 'approve':
            previous = entries.get(reference_key)
            if not coordinator and previous and all(previous[k] == decision[k] for k in ('sha256', 'mode')):
                del entries[reference_key]
            continue
        row = rows[key]
        entry = {k: row[k] for k in PICTURE | {'intent'}}
        if look is not None:
            entry['look'] = look
        author = doc['by'] if coordinator else approval_author(doc, decision)
        entry['approval'] = dict(by=author, file=filename, candidates=candidate_id,
                                 capture_run=row['boot_id'], capture_commit=row['commit'])
        if author == 'agent':
            entry['approval'].update({k: decision[k] for k in ('evidence', 'delegation')})
        if coordinator:
            entry['approval']['verdicts_file'] = verdict_file
        previous = entries.get(reference_key)
        if previous and previous['sha256'] == row['sha256'] and previous['mode'] == row['mode'] and 'native' in previous:
            entry['native'] = previous['native']
        entries[reference_key] = entry
    # Retire the copied key once each U11 page has coordinator approval.
    if coordinator:
        intents = SCREEN_TABLE['intent_layout']()
        for case, pages in intents['r240_gpu_folds']().items():
            if all((row := entries.get(('gt710', 'gpu', case, page))) is not None
                   and row['approval']['by'] in COORDINATORS
                   and row['mode'] == intents['R240_GPU_MODE'] for page in pages):
                entries.pop(('gt710', 'gpu', case, 'intent'), None)
    # A shared row stays shared until a decision changes one target's key.
    grouped = {}
    for (who, *key), row in sorted(entries.items(), key=lambda item: (item[0][1:], item[0][0])):
        if id(row) not in grouped:
            grouped[id(row)] = dict(row, targets=[]) if who is not None else row
        if who is not None:
            grouped[id(row)]['targets'].append(who)
    table['entries'] = list(grouped.values())
    validate_table(table, path, {filename: doc}, verdict_files)
    return {filename: raw, **verdict_files}


def derive_native(table, path, directory):
    entries, _ = validate_table(table, path)
    target = 'gt710' if table['version'] == 2 else None
    run = read_json(directory / 'run.json')
    require(type(run) is dict and run.get('platform') == 'metal' and run.get('arch') == 'x86_64' and
            run.get('mode') == 'suite' and run.get('evidenceEligible') is True and
            nonempty(run.get('id')) and matches(HEX40, run.get('commit')), 'not an eligible native suite run')
    evidence = read_json(directory / 'screen-crc.json')
    fields(evidence, {'version', 'run', 'commit', 'checkpoints'})
    require(type(evidence['version']) is int and evidence['version'] == 1 and
            evidence['run'] == run['id'] and evidence['commit'] == run['commit'], 'native run identity mismatch')
    # Use the existing serial grammar without changing the shared scorer.
    spec = importlib.util.spec_from_file_location('screen_verdict', ROOT / 'scripts/screen-verdict.py')
    scorer = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(scorer)
    spec = importlib.util.spec_from_file_location('screen_crc_export', ROOT / 'scripts/metal/screen-crc-export.py')
    codec = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(codec)
    serial = (directory / 'serial.txt').read_text(encoding='utf-8')
    suites = {capture['suite'] for capture in evidence.get('checkpoints', [])}
    for suite in suites:
        scorer.proof_mode(suite, serial, run)
    records = {}
    reported = set()
    for line in serial.splitlines():
        case = re.match(rf'^SUITE ({NAME}) CASE ({NAME}/{NAME}) ', line)
        if case:
            reported.add((case[1], case[2]))
        if not re.match(r'^SUITE \S+\s+SCREEN(?:\s|$)', line):
            continue
        match = scorer.RECORD.fullmatch(line)
        require(match is not None, 'malformed native SCREEN')
        record = match.groupdict()
        key = tuple(record[k] for k in ('suite', 'case', 'checkpoint'))
        require(key not in records and key[:2] in reported, 'duplicate SCREEN or SCREEN before CASE')
        records[key] = record
    require(type(evidence['checkpoints']) is list and bool(evidence['checkpoints']), 'missing native checkpoints')
    seen = set()
    for capture in evidence['checkpoints']:
        fields(capture, IDENTITY | {'backend', 'output_config', 'binding_before', 'binding_after',
                                    'elapsed_us', 'disarmed', 'display_error', 'status', 'samples'},
               {'secondary_absent'})
        key = identity(capture)
        require(key not in seen, 'duplicate native checkpoint')
        seen.add(key)
        reference_key = (target, *key)
        require(reference_key in entries and key in records, 'native checkpoint has no approved parent or SCREEN')
        parent, record = entries[reference_key], records[key]
        require(matches(MODE, record['binding']), 'missing native scanout binding')
        w, h = map(int, record['mode'].split('x'))
        bw, bh = map(int, record['binding'].split('x'))
        require(bw >= w and bh >= h, 'native binding smaller than mode')
        require(record['sha'] == parent['sha256'] and record['mode'] == parent['mode'],
                'native parent did not match in this run')
        require(type(capture['backend']) is int and capture['backend'] == 6 and
                uint(capture['elapsed_us']) and capture['elapsed_us'] <= 250000 and
                capture['disarmed'] is True and type(capture['display_error']) is int and
                capture['display_error'] == 0, 'invalid native capture outcome')
        # Context status: MIT crc907d.c, pinned in THIRD_PARTY_NOTICES.
        # Bit 0 is completion; bits 1..5 are overflow.
        require(uint(capture['status']) and capture['status'] & 1 and not capture['status'] & 0x3e,
                'unfinished or overflowed CRC context')
        for binding in (capture['binding_before'], capture['binding_after']):
            fields(binding, {'resource', 'present_fence'})
            require(all(type(v) is int and 0 < v <= 0xffffffffffffffff for v in binding.values()),
                    'invalid pinned binding')
        require(capture['binding_before'] == capture['binding_after'], 'binding moved during capture')
        config = capture['output_config']
        fields(config, {'mode', 'raster', 'viewport', 'out', 'sources', 'methods'})
        require(config['mode'] == record['mode'] and config['raster'] == record['raster'] and
                config['out'] == record['out'] and matches(MODE, config['raster']) and
                matches(r'sor[0-9]+', config['out']), 'native output configuration mismatch')
        require(type(config['sources']) is list and len(config['sources']) == 2 and
                config['sources'][0] == config['out'] and matches(r'rg[0-9]+', config['sources'][1]),
                'invalid CRC sources')
        viewport = config['viewport']
        require(type(viewport) is list and len(viewport) == 4 and all(uint(v) for v in viewport) and
                viewport[2] > 0 and viewport[3] > 0, 'invalid viewport')
        rw, rh = map(int, config['raster'].split('x'))
        require(viewport[0] + viewport[2] <= rw and viewport[1] + viewport[3] <= rh, 'viewport outside raster')
        methods = config['methods']
        require(type(methods) is list and bool(methods) and all(type(m) is list and len(m) == 2 and
                all(uint(v) for v in m) and m[0] % 4 == 0 for m in methods), 'invalid output methods')
        require([m[0] for m in methods] == sorted({m[0] for m in methods}), 'output methods must be unique and sorted')
        crc, crc2 = codec.validate_record(capture)
        require((crc, crc2) == (record['crc'], record['crc2']), 'unstable CRC or serial CRC mismatch')
        native = dict(out=config['out'], raster=config['raster'], config=digest(config),
                      crc=record['crc'], crc2=record['crc2'], derived_from_run=run['id'], commit=run['commit'])
        if crc2 == 'none':
            native.update(backend=6, secondary_absent=capture['secondary_absent'])
        native_key = native_row(native)
        parent['native'] = [row for row in parent.get('native', []) if native_row(row) != native_key] + [native]
    validate_table(table, path)


def atomic_write(path, data):
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(dir=path.parent, prefix='.screens-', delete=False) as out:
            temporary = Path(out.name)
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
        os.replace(temporary, path)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('candidates', nargs='?', type=Path)
    parser.add_argument('approval', nargs='?', type=Path)
    parser.add_argument('--table', type=Path, default=ROOT / 'docs/suites/frames/screens.json')
    parser.add_argument('--target', choices=('arm64', 'gt710'), help='destination in a v2 table')
    parser.add_argument('--verdicts', type=Path, help='coordinator judge verdict file for --target gt710')
    parser.add_argument('--native', type=Path, metavar='RUN_DIRECTORY')
    parser.add_argument('--look', choices=LOOKS,
                        help='the look the approved pictures show; screen-verdict judges them only in that look')
    args = parser.parse_args()
    try:
        require((args.native is not None and args.candidates is None and args.approval is None) or
                (args.native is None and args.candidates is not None and args.approval is not None),
                'supply candidates and approval, or --native RUN_DIRECTORY')
        table = read_json(args.table)
        saved = {}
        if args.native:
            require(args.target is None and args.verdicts is None, '--native selects the GT 710 target and uses no decisions')
            derive_native(table, args.table, args.native)
        else:
            saved = import_decisions(table, args.table, args.candidates, args.approval, args.target, args.verdicts,
                                     args.look)
        data = (json.dumps(table, indent=2, sort_keys=True, ensure_ascii=False, allow_nan=False) + '\n').encode()
        for filename, raw in saved.items():
            approval_path = args.table.parent / filename
            approval_path.parent.mkdir(exist_ok=True)
            try:
                with approval_path.open('xb') as out:
                    out.write(raw)
                    out.flush()
                    os.fsync(out.fileno())
            except FileExistsError:
                require(approval_path.read_bytes() == raw, 'existing approval evidence differs')
        atomic_write(args.table, data)
        print(f'SCREENS UPDATED entries={len(table["entries"])}')
    except (OSError, UnicodeError, ValueError, KeyError, TypeError, Image.DecompressionBombError) as exc:
        print(f'approve failed: {exc}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
