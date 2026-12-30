#!/usr/bin/env python3
"""Lay out the manual pages of an image with their index, `whatis`: manuals.py DIRECTORY

DIRECTORY is /usr/share/man of the image. The pages are Wonderland's, those of the commands that only
Breenix has, and those of the two programs with repositories of their own, whose folders in build/
scripts/licenses.py has put there.
"""
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def main():
    if len(sys.argv) != 2 or sys.argv[1].startswith('-'):
        sys.exit(__doc__)
    to = Path(sys.argv[1])
    subprocess.run([sys.executable, ROOT / 'userland/man/install.py', to, ROOT / 'userspace/commands/man'], check=True)
    index = to / 'whatis'
    lines = index.read_bytes().splitlines(keepends=True)
    # Pages in mdoc, from which install.py takes no summary.
    for name in ('bcrypt-pbkdf', 'yescrypt-hash'):
        page = (ROOT / 'build' / name / f'{name}.1').read_bytes()
        (to / 'man1' / f'{name}.1').write_bytes(page)
        lines += [name.encode() + b'\t1\t' + summary + b'\n' for summary in re.findall(rb'^\.Nd (.*)$', page, re.MULTILINE)]
    index.write_bytes(b''.join(sorted(lines)))
    for path in to.rglob('*'):
        path.chmod(0o755 if path.is_dir() else 0o644)


if __name__ == '__main__':
    main()
