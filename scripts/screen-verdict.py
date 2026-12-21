#!/usr/bin/env python3
"""Compare SCREEN records with the shared approved screen table.

Native scoring requires --config with the output configuration digest. Host
captures are digest files at DIR/SUITE/CATEGORY/CASE/CHECKPOINT.sha256.
Each supplied capture must name a serial checkpoint and match its digest.
"""
import argparse
from functools import lru_cache
import json
import re
import runpy
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
NAME = r'[a-z0-9]+(?:-[a-z0-9]+)*'
CASE = rf'{NAME}/{NAME}'
MODE = r'[1-9][0-9]*x[1-9][0-9]*'
HEX64 = r'[0-9a-f]{64}'
TARGETS = ('arm64', 'gt710')
SECONDARY_ABSENT_REASON = 'gk208-rg-no-words-u13'
DETAIL = r' errno=[1-9][0-9]* eio_reason=[0-9]+ failed_submission=[0-9]+'
RECORD = re.compile(
    rf'SUITE (?P<suite>{NAME}) SCREEN (?P<case>{CASE}) (?P<checkpoint>{NAME}) '
    rf'(?:error=(?P<error>{NAME})(?:{DETAIL})?|unobservable reason=(?P<unobservable>device-reset|target-invalidated)(?:{DETAIL})?|sha256=(?P<sha>{HEX64}) mode=(?P<mode>{MODE})'
    rf' binding=(?P<binding>{MODE})'
    rf'(?: crc=(?P<crc>[0-9a-f]{{8}}) crc2=(?P<crc2>[0-9a-f]{{8}}|none)'
    rf' raster=(?P<raster>{MODE}) out=(?P<out>sor[0-9]+))?)\Z')


PERTURB_FIELDS = (
    rf'(?:phase=(?P<phase>[1-4]) sha256=(?P<sha>{HEX64}) mode=(?P<mode>{MODE}) binding=(?P<binding>{MODE})'
    rf' crc=(?P<crc>[0-9a-f]{{8}}) crc2=(?P<crc2>[0-9a-f]{{8}}|none) raster=(?P<raster>{MODE}) out=(?P<out>sor[0-9]+)'
    r' resource=(?P<resource>[1-9][0-9]*) present_fence=(?P<present_fence>[1-9][0-9]*)'
    r' fired=(?P<fired>[0-9]+) disarmed=(?P<disarmed>[01])|error=sequence-failed)')
PERTURB_RECORD = re.compile(rf'SUITE (?P<suite>{NAME}) SCREENPERTURB (?P<case>{CASE}) end {PERTURB_FIELDS}\Z')

@lru_cache(maxsize=1)
def intent_layout():
    return runpy.run_path(str(ROOT / 'scripts/metal/intent_manifest.py'))


def proof_mode(suite, serial, run):
    if type(run) is not dict:
        raise ValueError('invalid host run record')
    host = run.get('screenProof', False)
    if type(host) is not bool:
        raise ValueError('invalid host screenProof')
    starts = re.findall(rf'^SUITE {re.escape(suite)} START [^\n]*$', serial, re.M)
    if len(starts) != 1:
        raise ValueError('expected one suite START record')
    shape = rf'SUITE {re.escape(suite)} START cases=[0-9]+(?: only=\S+)?(?: pace_ms=[1-9][0-9]*)?(?P<proof> screen_proof=on)?'
    start = re.fullmatch(shape, starts[0])
    if not start:
        raise ValueError('malformed suite START record')
    guest = bool(start['proof'])
    if guest != host:
        raise ValueError('guest and host screen proof modes disagree')
    return guest


def table_index(table):
    """Expand explicitly shared references into independent target keys."""
    approved, absent = {}, {}
    version = table['version']
    if type(version) is not int or version not in (1, 2):
        raise ValueError('unsupported table version')
    for row in table['entries']:
        targets = row['targets'] if version == 2 else [None]
        if version == 2 and (type(targets) is not list or not targets or
                             any(target not in TARGETS for target in targets)):
            raise ValueError('invalid reference targets')
        for target in targets:
            key = (target, row['suite'], row['case'], row['checkpoint'])
            if key in approved:
                raise ValueError(f'duplicate screen reference {key}')
            approved[key] = row
    if version == 2:
        for row in table.get('hardwareAbsent', []):
            key = (row['target'], row['suite'], row['case'], row['checkpoint'])
            if (row.keys() != {'target', 'suite', 'case', 'checkpoint', 'reason', 'surface', 'display'}
                    or key[0] not in TARGETS or key[3] != 'end' or row['reason'] != 'oversized-offscreen'
                    or not all(re.fullmatch(MODE, row[field]) for field in ('surface', 'display'))):
                raise ValueError(f'invalid hardware-absent checkpoint {key}')
            surface, display = (tuple(map(int, row[field].split('x'))) for field in ('surface', 'display'))
            if not any(s > d for s, d in zip(surface, display)) or key in approved or key in absent:
                raise ValueError(f'invalid or duplicate hardware-absent checkpoint {key}')
            absent[key] = row
    return approved, absent


def reference_target(table, run, target):
    # A retained boot can carry its own v1 definition. Its historical verdict
    # uses the shared table it was originally measured against.
    if table['version'] == 1:
        if target is not None:
            raise ValueError('version 1 screen table has no target keys')
        return None
    platform, arch = run.get('platform'), run.get('arch')
    declared = {('qemu', 'aarch64'): 'arm64', ('metal', 'x86_64'): 'gt710'}.get((platform, arch))
    if (platform is not None or arch is not None) and (declared is None or target not in (None, declared)):
        raise ValueError('screen reference target differs from run platform or architecture')
    target = declared if target is None else target
    if target not in TARGETS:
        raise ValueError('screen reference target required')
    return target


def case_looks(suite, serial):
    """The look each case reports it was drawn in: `SUITE s VALUE c look-NAME=1bool`."""
    looks = {}
    for case, name in re.findall(rf'^SUITE {re.escape(suite)} VALUE ({CASE}) look-({NAME})=1bool$', serial, re.M):
        if looks.setdefault(case, name) != name:
            raise ValueError(f'{case} reports two looks')
    return looks


def score(manifest, serial, table, native=False, config=None, captures=None, ineligible=None, run=None, backend=None,
          *, target=None, look_differs=None):
    suite = manifest['id']
    proof = proof_mode(suite, serial, {} if run is None else run)
    declared = None if run is None else run.get('backend')
    if backend is None:
        backend = declared if declared is not None else (6 if native else None)
    elif declared is not None and (type(declared) is not int or declared != backend):
        raise ValueError('caller and run backends disagree')
    cases = {f"{category['id']}/{case['id']}" for category in manifest['categories']
             for case in category['cases']}
    references, hardware_absent = table_index(table)
    target = reference_target(table, {} if run is None else run, target)
    if native and target not in (None, 'gt710'):
        raise ValueError('native CRC scoring requires the GT 710 target')
    for _, name, case, checkpoint in (*references, *hardware_absent):
        if name == suite and case not in cases:
            raise ValueError(f'invalid table entry {(case, checkpoint)}')
    approved = {(case, checkpoint): row for (who, name, case, checkpoint), row in references.items()
                if who == target and name == suite and (proof or checkpoint == 'end')}
    # A picture approved for one look (the whole-desktop references, ruling DEV-543(2)) is
    # judged only in a run whose case reports that look; a run in another look reports it.
    looks = case_looks(suite, serial)
    unjudged = set()
    for key, row in list(approved.items()):
        if 'look' not in row:
            continue
        reported = looks.get(key[0])
        if reported is None:
            raise ValueError(f'{key[0]} reports no look for its {row["look"]} picture')
        if reported != row['look']:
            del approved[key]
            unjudged.add(key)
            if look_differs is not None:
                look_differs.append((key[0], key[1], reported, row['look']))
    required_pages = {}
    folded_cases = set()
    if proof and target == 'gt710' and suite == 'gpu':
        intents = intent_layout()
        for case, pages in intents['r240_gpu_folds']().items():
            if not any(('arm64', suite, case, checkpoint) in references
                       for checkpoint in ('intent', *pages)):
                continue
            approved.pop((case, 'intent'), None)
            folded_cases.add(case)
            required_pages.update(((case, page), intents['R240_GPU_MODE']) for page in pages)
    records = {}
    reported = set()
    seen = set()
    for line in serial.splitlines():
        if line.startswith(f'SUITE {suite} SCREENPERTURB ') and not proof:
            raise ValueError('perturbation in production capture')
        case = re.match(rf'^SUITE {re.escape(suite)} CASE ({CASE}) ', line)
        if case:
            reported.add(case[1])
        if not re.match(rf'^SUITE {re.escape(suite)}\s+SCREEN(?:\s|$)', line):
            continue
        match = RECORD.fullmatch(line)
        if not match:
            raise ValueError(f'malformed SCREEN line: {line}')
        record = match.groupdict()
        if record['crc'] == '00000000' or record['crc2'] == '00000000':
            raise ValueError('numeric zero CRC is not an absence')
        # claim-lint:ok: U13 backend contract tested in tests/screen_sor_crc_test.py.
        # Backend admission also applies to the native tools' picture-only pass;
        # --native additionally requires an approved output CRC row below.
        if record['crc2'] == 'none' and (type(backend) is not int or backend != 6):
            raise ValueError('secondary absence requires backend 6')
        if record['binding']:
            w, h = map(int, record['mode'].split('x'))
            bw, bh = map(int, record['binding'].split('x'))
            if bw < w or bh < h:
                raise ValueError('binding smaller than mode')
        key = (record['case'], record['checkpoint'])
        if (key[0] in folded_cases and re.fullmatch(r'intent(?:-p[1-9][0-9]*)?', key[1])
                and key not in required_pages):
            raise ValueError(f'unexpected folded checkpoint {key[0]} {key[1]}')
        if (target, suite, *key) in hardware_absent:
            raise ValueError(f'unexpected hardware-absent checkpoint {key[0]} {key[1]}')
        if not proof and re.fullmatch(r'intent(?:-p[1-9][0-9]*)?',key[1]):
            raise ValueError('intent checkpoint in production capture')
        if key[0] not in cases:
            raise ValueError(f'SCREEN names unknown case {key[0]}')
        if key[0] not in reported:
            raise ValueError(f'SCREEN precedes CASE for {key[0]}')
        if key in seen:
            raise ValueError(f'duplicate checkpoint {key[0]} {key[1]}')
        seen.add(key)
        if record['unobservable']:
            if key[1] != 'end':
                raise ValueError('only end checkpoints may declare an unobservable state')
            if ineligible is not None:
                ineligible.append((key[0], key[1], record['unobservable']))
            continue
        if record['error']:
            raise ValueError(f'checkpoint {key[0]} {key[1]} error={record["error"]}')
        records[key] = record
    for (case, checkpoint), mode in required_pages.items():
        record = records.get((case, checkpoint))
        if record is None:
            raise ValueError(f'missing checkpoint {case} {checkpoint}')
        if record['mode'] != mode:
            raise ValueError(f'digest or mode mismatch for {case} {checkpoint}')
    for key, entry in approved.items():
        if key not in records:
            raise ValueError(f'missing checkpoint {key[0]} {key[1]}')
        record = records[key]
        if record['sha'] != entry['sha256'] or record['mode'] != entry['mode']:
            raise ValueError(f'digest or mode mismatch for {key[0]} {key[1]}')
        if native:
            rows = [row for row in entry.get('native', [])
                    if row['config'] == config and row['out'] == record['out']
                    and row['raster'] == record['raster']]
            if (not record['crc'] or len(rows) != 1 or
                    any(record[field] != rows[0][field] for field in ('crc', 'crc2'))):
                raise ValueError(f'native CRC or configuration mismatch for {key[0]} {key[1]}')
            if record['crc2'] == 'none' and (type(rows[0].get('backend')) is not int or rows[0]['backend'] != 6 or
                    rows[0].get('secondary_absent') != SECONDARY_ABSENT_REASON):
                raise ValueError('native row lacks backend-6 secondary absence reason')
    for case, checkpoint in sorted(required_pages.keys() - approved.keys()):
        raise ValueError(f'unapproved checkpoint {case} {checkpoint}')
    if captures is not None:
        if not captures.is_dir():
            raise ValueError(f'host captures directory not found: {captures}')
        for path in sorted(captures.rglob('*.sha256')):
            parts = path.relative_to(captures).parts
            if len(parts) != 4 or parts[0] != suite:
                raise ValueError(f'invalid host capture path: {path}')
            key = (f'{parts[1]}/{parts[2]}', path.stem)
            digest = path.read_text(encoding='utf-8').strip()
            if key not in records or digest != records[key]['sha']:
                raise ValueError(f'host capture mismatch for {key[0]} {key[1]}')
    extra = sorted(records.keys() - approved.keys() - unjudged)
    return len(approved), extra


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('manifest', type=Path)
    parser.add_argument('serial_log', type=Path)
    parser.add_argument('--table', type=Path, default=ROOT / 'docs/suites/frames/screens.json')
    parser.add_argument('--run', type=Path, help='boot run.json')
    parser.add_argument('--target', choices=TARGETS, help='screen reference target (required without run metadata for v2)')
    parser.add_argument('--native', action='store_true')
    parser.add_argument('--backend', type=int, choices=(4, 5, 6), help='capture backend (native CRC matching defaults to 6)')
    parser.add_argument('--config', help='SHA-256 of native output configuration (required with --native)')
    parser.add_argument('--host-captures', type=Path)
    args = parser.parse_args()
    try:
        if args.native and (not args.config or not re.fullmatch(HEX64, args.config)):
            raise ValueError('--native requires a 64-hex --config')
        manifest = json.loads(args.manifest.read_text(encoding='utf-8'))
        table = json.loads(args.table.read_text(encoding='utf-8'))
        ineligible, look_differs = [], []
        count, extra = score(manifest, args.serial_log.read_text(encoding='utf-8'), table,
                             args.native, args.config, args.host_captures, ineligible,
                             json.loads(args.run.read_text(encoding='utf-8')) if args.run else {}, args.backend,
                             target=args.target, look_differs=look_differs)
    except (OSError, UnicodeError, ValueError, KeyError, TypeError) as exc:
        print(f'SCREENS FAIL: {exc}')
        return 1
    print(f'SCREENS PASS approved={count} matched={count} unapproved={len(extra)}')
    for case, checkpoint, reason in ineligible:
        print(f'INELIGIBLE {case} {checkpoint} reason={reason}')
    for case, checkpoint, look, approved in look_differs:
        print(f'LOOK-DIFFERS {case} {checkpoint} look={look} approved={approved} (not judged)')
    for case, checkpoint in extra:
        print(f'UNAPPROVED {case} {checkpoint}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
