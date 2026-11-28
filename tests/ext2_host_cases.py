"""Run named cases in the ext2 host crate and reject an empty libtest selection."""
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def run(*cases):
    command = ['cargo', 'test', '--manifest-path', 'tools/ext2-host-tests/Cargo.toml', '--lib', '--']
    if sys.argv[1:]:
        subprocess.run(command + sys.argv[1:], cwd=ROOT, check=True)
        return
    result = subprocess.run(command + ['--exact', *cases], cwd=ROOT,
                            text=True, stdout=subprocess.PIPE)
    print(result.stdout, end='')
    result.check_returncode()
    for case in cases:
        if f'test {case} ... ok' not in result.stdout:
            raise SystemExit(f'Ext2 host crate did not pass {case}')
