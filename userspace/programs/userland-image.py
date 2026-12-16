"""Emit build.sh's binary[:elf] entries for the ordinary images."""
from fnmatch import fnmatchcase
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]


def main():
    metadata = json.loads(subprocess.check_output([
        'cargo', 'metadata', '--locked', '--no-deps', '--format-version=1',
        '--manifest-path', ROOT / 'userland/Cargo.toml']))
    layout = (ROOT / 'libs/libbreenix/src/layout.tsv').read_text()
    patterns = [row[1] for line in layout.splitlines() if (row := line.split()) and row[0] == 'bin']
    applets = set(Path(sys.argv[1]).read_text().splitlines())
    for package in metadata['packages']:
        name = package['name']
        bins = [target['name'] for target in package['targets'] if 'bin' in target['kind']]
        if not bins:
            continue
        if name not in bins or not any(fnmatchcase(name, pattern) for pattern in patterns):
            sys.exit(f'No matching binary and layout for userland package {name}')
        # Keep the fixture inode intact until install-layout unlinks the public applet.
        print(f'{name}:userland-{name}' if name in applets else name)


if __name__ == '__main__':
    main()
