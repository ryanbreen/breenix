"""Run from the checkout root with a scratch directory and bcapture.

The revisions come from Breenix's history at base. BU_HISTORY_REPO names a Breenix
clone that has it; by default the checkout itself, which in Wonderland's own tree
does not.
"""
import json
import os
from collections import Counter
from fractions import Fraction
from pathlib import Path
import random
import re
import subprocess
import sys

root = Path(sys.argv[1])
base = '758cc80290de'
history = os.environ.get('BU_HISTORY_REPO', '.')


def revisions():
    raw = subprocess.check_output([
        'git', '-C', history, 'log', base, '--no-merges', '--format=', '--raw', '--no-abbrev',
        '--diff-filter=M', '--no-renames', '--', 'userland/**/*.rs',
        'xtask/src/*.rs', 'tools/bdev/src/*.rs', 'tools/bcapture/src/*.rs',
        'userspace/programs/*.rs'])
    pairs = []
    for row in raw.splitlines():
        if row.startswith(b':'):
            pairs.append(row.split()[2:4])
    ids = list(dict.fromkeys(blob for pair in pairs[:600] for blob in pair))
    batch = subprocess.check_output(['git', '-C', history, 'cat-file', '--batch'],
                                    input=b'\n'.join(ids) + b'\n')
    blobs = {}
    pos = 0
    for blob in ids:
        end = batch.index(b'\n', pos)
        size = int(batch[pos:end].split()[-1])
        blobs[blob] = batch[end+1:end+1+size]
        pos = end + size + 2
    assert len(pairs) >= 600
    return [(blobs[a], blobs[b]) for a, b in pairs[:600]]


def capture(tool, cases):
    suite = root / tool
    for name in ['fixtures', 'inputs', 'golden']:
        (suite / name).mkdir(parents=True, exist_ok=True)
    manifest = []
    for i, (args, files, stdin) in enumerate(cases):
        key = f'r{i}'
        entries = [dict(kind='file', path=name, hex=data.hex())
                   for name, data in files.items()]
        (suite / 'fixtures' / f'{key}.json').write_text(json.dumps(dict(entries=entries)))
        (suite / 'inputs' / f'{key}.in').write_bytes(stdin)
        manifest.append(dict(id=key, fixture=key, argv=args, source='gnu'))
    (suite / 'manifest.json').write_text(json.dumps(dict(
        program=tool, binary=tool, format=1, cases=manifest)))
    env = os.environ.copy()
    if tool == 'diff':
        env['BCAPTURE_DIFF_HISTORY'] = '1'
    subprocess.run([sys.argv[2], '--debian', suite], check=True, env=env)


def patches(pairs):
    rng = random.Random(3830)
    sources = [a.split(b'\n')[:-1] for a, _ in pairs if a.count(b'\n') >= 40]
    for batch in range(133):
        files = {}
        delta = bytearray()
        for j in range(30):
            name = f'f{j}'
            rows = rng.choice(sources)
            first = rng.randrange(len(rows) - 39)
            # Quote source lines so embedded command help cannot be
            # mistaken for oracle usage output or a placement marker.
            rows = [b'|' + line for line in rows[first:first+40]]
            # A displaced copy competes with the expected site at lower fuzz.
            p = rng.randrange(3, 17)
            q = rng.randrange(23, 37)
            rows[q-3:q+4] = rows[p-3:p+4]
            target = rows.copy()
            for at in (p, q):
                for k in rng.sample([-3, -2, 2, 3], rng.randrange(3)):
                    target[at+k] = b'\xff'
            del target[:rng.randrange(5)]
            files[name] = b''.join(row+b'\n' for row in target)
            delta.extend(f'--- {name}\n+++ {name}\n'.encode())
            for at in (p, q):
                delta.extend(f'@@ -{at-2},7 +{at-2},7 @@\n'.encode())
                for i in range(at-3, at+4):
                    delta.extend((b'-' if i == at else b' ') + rows[i] + b'\n')
                    if i == at:
                        delta.extend(f'+marker-{batch}-{j}-{at}\n'.encode())
        yield ['-s', '-f', '-o', '-'], files, delta


def depth(a, b):
    # Bit-parallel LCS. Set bits mark increments in the current DP row.
    masks = {}
    for i, row in enumerate(a):
        masks[row] = masks.get(row, 0) | (1 << i)
    s = 0
    for row in b:
        x = s | masks.get(row, 0)
        s = x & ~(x - ((s << 1) | 1))
    return (len(a) + len(b) + 1) // 2 - s.bit_count()


def calibrate(pairs):
    raw, common = [], []
    offsets = []
    for left, right in pairs:
        a, b = [data.split(b'\n') for data in (left, right)]
        for rows in (a, b):
            if not rows[-1]:
                rows.pop()
            else:
                rows[-1] += b'\n'  # distinguish unterminated rows
        x, y = set(a), set(b)
        # Move a leading block beyond both search budgets. Measure the
        # closest unique pair in units of combined input length.
        counts = Counter(a)
        unique = [i for i, row in enumerate(a) if counts[row] == 1]
        n = len(a)
        for shift in (n // 2, n // 3, n // 4):
            if shift > 155 and unique:
                distance = min(abs(i - n // 2) + abs((i - shift) % n - n // 2)
                               for i in unique)
                offsets.append(Fraction(distance, 2 * n))
        raw.append(depth(a, b))
        common.append(depth([r for r in a if r in y], [r for r in b if r in x]))
    budgets = sorted(raw)[len(raw) * 99 // 100 - 1], max(common)
    print('p99 raw, max common', budgets)
    assert budgets == (155, 51)
    print('moves, maximum nearest offset', len(offsets), max(offsets))
    assert max(offsets) == Fraction(1, 4)


def check(tool):
    suite = root / tool
    exe = Path(os.getenv('BU_HISTORY_EXE', f'userland/target/release/{tool}')).resolve()
    work = root / 'work'
    work.mkdir(exist_ok=True)
    misses = 0
    hunks = 0
    context = 0
    actual_context = 0
    cases = json.loads((suite / 'manifest.json').read_bytes())['cases']
    for case in cases:
        key = case['id']
        fixture = json.loads((suite / 'fixtures' / f'{key}.json').read_bytes())
        for entry in fixture['entries']:
            (work / entry['path']).write_bytes(bytes.fromhex(entry['hex']))
        stdin = (suite / 'inputs' / f'{key}.in').read_bytes()
        result = subprocess.run([exe, *case['argv']], cwd=work, input=stdin,
                                capture_output=True)
        expected = (suite / 'golden' / f'{key}.out').read_bytes()
        code = int((suite / 'golden' / f'{key}.status').read_bytes())
        assert code in (0, 1) and result.returncode == code, (key, result.stderr)
        if tool == 'patch':
            # Replacements preserve line counts. Each unique marker identifies
            # the selected line, or is absent when that hunk was rejected.
            def positions(data):
                return {line: i for i, line in enumerate(data.split(b'\n'))
                        if line.startswith(b'marker-')}
            ours, gnu = positions(result.stdout), positions(expected)
            for marker in stdin.split(b'\n'):
                if marker.startswith(b'+marker-'):
                    hunks += 1
                    tag = marker[1:]
                    if ours.get(tag) != gnu.get(tag):
                        print(key, tag, ours.get(tag), gnu.get(tag))
                        misses += 1
            if result.stdout != expected and ours == gnu:
                raise AssertionError(key)
        else:
            for match in re.finditer(rb'^@@ .*? @@\n((?: [^\n]*\n)*)', expected, re.M):
                context = max(context, match[1].count(b'\n'))
            for match in re.finditer(rb'^@@ .*? @@\n((?: [^\n]*\n)*)', result.stdout, re.M):
                actual_context = max(actual_context, match[1].count(b'\n'))
            if result.stdout != expected:
                print('miss', key)
                misses += 1
    print(tool, hunks or len(cases), 'differences', misses)
    if tool == 'patch':
        assert hunks == 7980 and misses == 0
    else:
        assert actual_context == 3
        assert len(cases) == 600 and context == 3 and misses <= 6


if __name__ == '__main__':
    action = sys.argv[3]
    if action == 'calibrate':
        calibrate(revisions())
    elif action.startswith('check-'):
        check(action.removeprefix('check-'))
    elif action == 'diff':
        capture('diff', [(['-u', '-L', 'a', '-L', 'b', 'a', 'b'], dict(a=a, b=b), b'')
                         for a, b in revisions()])
    elif action == 'patch':
        capture('patch', patches(revisions()))
    else:
        raise ValueError(action)
