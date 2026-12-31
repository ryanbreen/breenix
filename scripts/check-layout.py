#!/usr/bin/env python3
"""Compare a built ext2 image's directories and metadata with the shared layout table, and refuse in it what
only our tests need (scripts/cloud/left_out.py), and trust in the keys that our tests publish."""
import argparse
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent / 'cloud'))
import left_out
import test_authorities


def check(image, table, dev_base=False):
    debugfs = shutil.which('debugfs')
    if debugfs is None:
        for directory in ('/usr/sbin', '/sbin', '/opt/homebrew/opt/e2fsprogs/sbin'):
            candidate = Path(directory) / 'debugfs'
            if candidate.is_file():
                debugfs = str(candidate)
                break
    if debugfs is None:
        raise ValueError('layout verification requires e2fsprogs debugfs')
    count = 0
    allowed = {}
    rows = table.read_text().splitlines()
    if dev_base:
        rows.extend(Path(__file__).with_name('devbox').joinpath('layout.tsv').read_text().splitlines())
    for line in rows:
        row = line.split()
        if row[:1] == ['rule']:
            row = ['file', 'etc/pam.d/' + row[1], '0644', '0', '0']
        if len(row) == 5 and row[0] == 'bin' and '*' not in row[1]:
            allowed['/' + row[2] + '/' + row[1]] = (int(row[3], 8), 0, int(row[4]))
        if len(row) == 3 and row[0] == 'link':
            text = subprocess.run([debugfs, '-R', 'stat /' + row[1], str(image)],
                                  text=True, capture_output=True, check=True).stdout
            if not re.search(r'Type:\s+symlink\b', text) or f'"{row[2]}"' not in text:
                raise ValueError('/' + row[1] + ': built image differs from layout table: ' + text.strip())
            count += 1
        if len(row) != 5 or row[0] not in ('dir', 'file'):
            continue
        kind, path, mode, uid, gid = row
        allowed['/' + path] = (int(mode, 8), int(uid), int(gid))
        result = subprocess.run([debugfs, '-R', 'stat /' + path, str(image)], text=True, capture_output=True, check=True)
        text = result.stdout
        attrs = re.search(r'Type:\s+(\w+)\s+Mode:\s+([0-7]+)', text)
        owner = re.search(r'User:\s+(\d+)\s+Group:\s+(\d+)', text)
        expected_kind = 'directory' if kind == 'dir' else 'regular'
        if not attrs or not owner or (attrs[1], int(attrs[2], 8), int(owner[1]), int(owner[2])) != (expected_kind, int(mode, 8), int(uid), int(gid)):
            raise ValueError('/' + path + ': built image differs from layout table: ' + text.strip())
        count += 1
    pending = [(2, '')]
    visited = set()
    while pending:
        inode, parent = pending.pop()
        if inode in visited:
            raise ValueError('directory inode appears twice: ' + parent)
        visited.add(inode)
        result = subprocess.run([debugfs, '-R', f'ls -p <{inode}>', str(image)], capture_output=True, check=True)
        if not result.stdout.strip():
            raise ValueError('unreadable image directory: ' + parent)
        for line in result.stdout.decode('utf-8', 'surrogateescape').splitlines():
            if not line:
                continue
            fields = line.split('/')
            if len(fields) < 7 or not fields[1].isdigit():
                raise ValueError('unreadable image directory: ' + parent)
            child, mode, uid, gid = int(fields[1]), int(fields[2], 8), int(fields[3]), int(fields[4])
            name = fields[5]
            if parent == '' and name == '.' and mode & 0o6000:
                raise ValueError('/: unlisted set-ID inode')
            if not child or name in ('.', '..'):
                continue
            path = parent + '/' + name
            if left_out.for_tests(path):
                raise ValueError(path + ': only our tests need it, so scripts/test_image.py adds it to their disk')
            if dev_base and parent == '/opt/breenix/rust':
                raise ValueError('dev image must leave /opt/breenix/rust empty: ' + path)
            if mode & 0o6000 and allowed.get(path) != (mode & 0o7777, uid, gid):
                raise ValueError(path + ': unlisted set-ID inode')
            if stat.S_ISDIR(mode):
                pending.append((child, path))
            if stat.S_ISREG(mode) and path.startswith(('/etc/ssl/', '/usr/share/ca-certificates/')):
                trusted = subprocess.run([debugfs, '-R', f'cat <{child}>', str(image)], capture_output=True, check=True)
                test_authorities.refuse(path, test_authorities.certificates(trusted.stdout))
    for name in ('passwd', 'group', 'shadow'):
        text = subprocess.run([debugfs, '-R', 'cat /etc/' + name, str(image)], capture_output=True, check=True).stdout
        accounts = {line.split(':')[0] for line in text.decode().splitlines()}
        if tests := accounts & {record.split(':')[0] for record in left_out.ACCOUNTS}:
            raise ValueError(f'/etc/{name}: accounts of our tests: ' + ', '.join(sorted(tests)))
    print(f'layout image metadata: {count} table rows passed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('image', type=Path)
    parser.add_argument('--dev-base', action='store_true', help='require the x86 development image layout')
    parser.add_argument('--table', type=Path, default=Path(__file__).resolve().parents[1] / 'libs/libbreenix/src/layout.tsv')
    args = parser.parse_args()
    check(args.image, args.table, args.dev_base)
