#!/usr/bin/env python3
"""workspace_top.py TREE: make TREE itself the top of the toolchain workspace in it.

Cargo hashes the absolute path of a dependency outside the workspace into its crate, even with rustc's path remapping,
and the hash orders a program's functions. bar's are in userland and libs. With the top above them, two trees at
different paths give the same bytes."""
import json
from pathlib import Path
import re
import sys


def move(tree):
    manifest = tree / 'toolchain/Cargo.toml'
    text, count = re.subn(r'^members = (\[.*\])$',
                          lambda found: 'exclude = ["libs", "userland"]\nmembers = '
                          + json.dumps([f'toolchain/{name}' for name in json.loads(found[1])]),
                          manifest.read_text(), flags=re.MULTILINE)
    if count != 1:
        raise ValueError('toolchain/Cargo.toml has no members on one line')
    (tree / 'Cargo.toml').write_text(text)
    manifest.unlink()
    (tree / 'toolchain/Cargo.lock').rename(tree / 'Cargo.lock')


if __name__ == '__main__':
    move(Path(sys.argv[1]))
