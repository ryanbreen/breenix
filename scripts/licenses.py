#!/usr/bin/env python3
"""Lay out the license texts of an image, or of the SDK.

  licenses.py DESTINATION [--sdk]
  licenses.py --list                 only say each path below DESTINATION, a tab, and the file it is

  breenix/          Breenix's license, EXCEPTIONS.md, THIRD_PARTY_NOTICES, and each license text that
                    the notices link to, at the same paths as in the repository, so that the links
                    lead there. The notices name the text of each font.
  wonderland/       the licenses and notices of the commands, at their paths in that repository
  guskit/           the licenses and the notice of Gus Kit
  breengel/         the licenses of BreenGL, whose libraries the programs that draw are built with
  bcrypt-pbkdf/     the license of that program
  yescrypt-hash/    the license of that program

DESTINATION is /usr/share/doc of the image. The SDK holds no command and no font, but it has the
notices whole, and BreenGL's licenses, for the drawing commands in libbreenix. Each text is a file
of a repository; none is written here. A font of fonts/ without one stops the script.
"""
import argparse
from pathlib import Path
import re
import shutil
import sys

from lanes import APART, pinned

ROOT = Path(__file__).resolve().parents[1]
LICENSE = re.compile(r'(^|/)licenses/|(^|/)(LICENSE|COPYRIGHT|NOTICE)[^/]*$|\.NOTICE$')
# What its own NOTICE files name of the commands and of the data that they are built with.
WONDERLAND = ('LICENSE-MIT', 'LICENSE-APACHE', 'NOTICE', 'userland/NOTICE', 'libs/libvt/NOTICE',
              'userland/setfont/fonts/LICENSE-DejaVu', 'userland/crates/bu-http/data/LICENSE-MPL-2.0.txt',
              'userland/data/unicode/LICENSE.txt', 'userland/data/collation/LICENSE.txt')

GUSKIT = ('LICENSE-MIT', 'LICENSE-APACHE', 'NOTICE')
BREENGEL = ('LICENSE-MIT', 'LICENSE-APACHE', 'crates/libshape/LICENSE-UNICODE')


def font_texts(notices, fonts):
    """The texts that the notices' table of fonts links to for each font."""
    rows = {name: re.findall(r'\]\(((?:licenses|fonts)/[^)]*)\)', rest)
            for name, rest in re.findall(r'^\| `([^`/]+\.ttf)` \|(.*)$', notices, re.MULTILINE)}
    return {font: rows.get(font, []) for font in fonts}


def texts(sdk):
    """Where each text goes, and the file that it is."""
    notices = (ROOT / 'THIRD_PARTY_NOTICES').read_text()
    without = [font for font, found in font_texts(notices, sorted(p.name for p in (ROOT / 'fonts').glob('*.ttf'))).items()
               if not found]
    if without:
        sys.exit(f'licenses: THIRD_PARTY_NOTICES links to no license text for {", ".join(without)}')
    names = {'LICENSE', 'EXCEPTIONS.md', 'THIRD_PARTY_NOTICES'}
    names.update(link for link in re.findall(r'\]\(([^):]+)\)', notices) if LICENSE.search(link))
    found = {f'breenix/{name}': ROOT / name for name in names}
    found.update({f'breengel/{name}': ROOT / 'build/breengel' / name for name in BREENGEL})
    if not sdk:
        found.update({f'wonderland/{name}': path for name, path in wonderland(ROOT / 'build/wonderland').items()})
        found.update({f'guskit/{name}': ROOT / 'build/guskit' / name for name in GUSKIT})
        for name in APART:
            pinned(ROOT, name)
            found[f'{name}/LICENSE'] = ROOT / 'build' / name / 'LICENSE'
    return found


def wonderland(tree):
    """The texts of the Wonderland checkout `tree`. An older one lacks the folders of data that came later."""
    found = {name: tree / name for name in WONDERLAND if '/' not in name or (tree / name).parent.is_dir()}
    without = [name for name, path in found.items() if not path.is_file()]
    if without:
        sys.exit(f'licenses: Wonderland has no {", ".join(without)}')
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('destination', nargs='?', type=Path)
    parser.add_argument('--sdk', action='store_true')
    parser.add_argument('--list', action='store_true')
    options = parser.parse_args()
    if options.list == bool(options.destination):
        parser.error('name a destination, or say --list')
    if options.list:
        for name, source in sorted(texts(options.sdk).items()):
            print(name, source.relative_to(ROOT), sep='\t')
        return
    for name, source in sorted(texts(options.sdk).items()):
        target = options.destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        target.chmod(0o644)


if __name__ == '__main__':
    main()
