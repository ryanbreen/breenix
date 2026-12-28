#!/usr/bin/env python3
"""Fail when a global symbol has two strong definitions among the std link's inputs.

  libc-duplicate-check.py --archive libc.a --tool-dir DIR [--link-inputs DEPS]

The std programs link with --allow-multiple-definition, so a second definition of a
symbol never fails the link: the first one in link order wins, and a leftover stub can
silently stand in for the function that replaced it. This check finds them first:

  - a global symbol defined strongly by two members of libc.a (two crates of the
    staticlib, which rustc never sees together), and
  - a C symbol (not a Rust-mangled one) defined strongly both by libc.a and by another
    input of the std link (--link-inputs: the folder of the std build's rlibs), which would take
    the place of libc.a's.

Weak definitions (compiler_builtins' mem* and str*) are the linker's to override and
are not reported. Rust-mangled symbols are expected in both libc.a and the std rlibs:
each bundles its own core and alloc.
"""
import argparse
import re
from pathlib import Path
import subprocess
import sys
import tempfile

STRONG = set('TDBRC')
LINE = re.compile(r'^(?P<archive>.*?)\[(?P<member>[^\]]*)\]: (?P<name>\S+) (?P<type>\S)')


def strong_definitions(nm, *archives):
    """{(archive, symbol): {member, ...}} for every strong global definition in `archives`."""
    if not archives:
        return {}
    # The paths go by a file: a folder that has seen many builds holds more than a command line does.
    with tempfile.NamedTemporaryFile('w', suffix='.rsp') as paths:
        paths.writelines(f'"{archive}"\n' for archive in archives)
        paths.flush()
        output = subprocess.run([str(nm), '-A', '--format=posix', '--defined-only', f'@{paths.name}'],
                                capture_output=True, text=True, check=True).stdout
    found = {}
    for line in output.splitlines():
        match = LINE.match(line)
        if match and match['type'] in STRONG:
            found.setdefault((match['archive'], match['name']), set()).add(match['member'])
    return found


def mangled(name):
    return name.startswith(('_ZN', '_R'))


def duplicates(nm, archive, link_inputs):
    """Every duplicate, as (symbol, [where it is defined])."""
    libc = {name: members for (_, name), members in strong_definitions(nm, archive).items()}
    found = [(name, sorted(f'{archive.name}[{m}]' for m in members))
             for name, members in libc.items() if len(members) > 1]
    # One process reads them all: a build has some nine hundred.
    for (other, name), members in strong_definitions(nm, *link_inputs).items():
        if name in libc and not mangled(name):
            found.append((name, sorted(f'{archive.name}[{m}]' for m in libc[name])
                          + sorted(f'{Path(other).name}[{m}]' for m in members)))
    return sorted(found)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--archive', type=Path, required=True)
    parser.add_argument('--tool-dir', type=Path, required=True)
    parser.add_argument('--link-inputs', type=Path)
    args = parser.parse_args()
    link_inputs = sorted(args.link_inputs.glob('*.rlib')) if args.link_inputs else []
    found = duplicates(args.tool_dir / 'llvm-nm', args.archive, link_inputs)
    for name, places in found:
        print(f'  ERROR: {name} is defined more than once: {", ".join(places)}', file=sys.stderr)
    if found:
        print(f'  ERROR: {len(found)} duplicate definition(s) in the std link inputs; '
              '--allow-multiple-definition would keep whichever links first', file=sys.stderr)
        return 1
    print(f'  libc duplicate check: no symbol defined twice ({args.archive.name}, '
          f'{len(link_inputs)} other link input(s))')
    return 0


if __name__ == '__main__':
    sys.exit(main())
