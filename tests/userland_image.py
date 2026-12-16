"""Exercise both ordinary image recipes with package names as ELF contents."""
from fnmatch import fnmatchcase
import json
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ROOT / 'userspace/programs'
TABLE = ROOT / 'libs/libbreenix/src/layout.tsv'


def expected():
    data = subprocess.check_output([
        'cargo', 'metadata', '--no-deps', '--locked', '--format-version=1',
        '--manifest-path', ROOT / 'userland/Cargo.toml'])
    rules = [row.split() for row in TABLE.read_text().splitlines() if row.startswith('bin ')]
    for package in json.loads(data)['packages']:
        if any('bin' in target['kind'] for target in package['targets']):
            name = package['name']
            dest = next(row[2] for row in rules if fnmatchcase(name, row[1]))
            yield name, Path(dest) / name


def recipe(work, arch):
    # Run the selection, build loop and staging list without compiling a guest.
    source = (PROGRAMS / 'build.sh').read_text()
    driver = work / 'recipe.sh'
    driver.write_text('set -e\n' +
                      source[source.index('# Ordinary seeds'):source.index('# Step 2: Build all')] +
                      'build_userland_package() { touch "$TESTS_DIR/$2.built"; }\n' +
                      source[source.index('        for entry in "${USERLAND_BINS'):source.index('        # Build the evidence')] +
                      source[source.index('# Each -p build'):source.index('# Check producer names')] +
                      'printf "%s\\n" "${STD_BINARIES[@]}"\n')
    entries = subprocess.check_output(['bash', driver], text=True, env=dict(
        os.environ, ARCH=arch, PROJECT_ROOT=str(ROOT), SCRIPT_DIR=str(PROGRAMS), TESTS_DIR=str(work)))
    for entry in entries.splitlines():
        name, _, alias = entry.partition(':')
        if (work / f'{name}.built').exists():
            (work / f'{alias or name}.elf').write_text(name)


def main():
    paths = dict(expected())
    print('Expected', len(paths), *sorted(paths))
    failures = []
    for arch in ('aarch64', 'x86_64'):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            root = work / 'image'
            (root / 'etc/breenix').mkdir(parents=True)
            (work / 'libc-busybox.links').write_bytes((ROOT / 'vendor/busybox/required-applets').read_bytes())
            recipe(work, arch)
            subprocess.run(['sh', ROOT / 'scripts/install-layout.sh', root, work, TABLE],
                           env=dict(os.environ, BREENIX_EXT2_OWNERS=str(work / 'owners')), check=True)
            missing = [name for name, path in paths.items()
                       if not (root / path).is_file() or (root / path).read_text() != name]
            if missing:
                failures.append(f'{arch} missing: {" ".join(sorted(missing))}')
            else:
                print(arch, 'installed', len(paths))
    if failures:
        raise SystemExit('\n'.join(failures))


if __name__ == '__main__':
    main()
