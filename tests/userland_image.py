"""Exercise both ordinary image recipes with package names as ELF contents."""
from fnmatch import fnmatchcase
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ROOT / 'userspace/programs'
TABLE = ROOT / 'libs/libbreenix/src/layout.tsv'
APPLETS = ROOT / 'vendor/busybox/required-applets'
sys.path.insert(0, str(ROOT / 'scripts'))
from devbox.dev_base import programs


def expected():
    applets = set(APPLETS.read_text().splitlines())
    rules = [row.split() for row in TABLE.read_text().splitlines() if row.startswith('bin ')]
    for name, path, _ in programs():
        if name in applets and next(row[1] for row in rules if fnmatchcase(name, row[1])) != name:
            raise SystemExit(f'missing explicit layout row for {name}')
        yield name, Path(path).relative_to('/')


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
    entries = subprocess.check_output(['bash', driver], cwd=work, text=True, env=dict(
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
            (work / 'libc-busybox.links').write_bytes(APPLETS.read_bytes())
            recipe(work, arch)
            subprocess.run(['sh', ROOT / 'scripts/install-layout.sh', root, work, TABLE],
                           env=dict(os.environ, BREENIX_EXT2_OWNERS=str(work / 'owners')), check=True)
            installed = {p.relative_to(root) for p in root.rglob('*')
                         if not p.is_symlink() and p.is_file() and p.stat().st_mode & 0o111}
            missing = [name for name, path in paths.items()
                       if path not in installed or (root / path).read_text() != name]
            extra = installed.difference(paths.values())
            if extra:
                failures.append(f'{arch} unexpected: {" ".join(sorted(map(str, extra)))}')
            if missing:
                failures.append(f'{arch} missing: {" ".join(sorted(missing))}')
            elif not extra:
                print(arch, 'installed', len(paths))
    if failures:
        raise SystemExit('\n'.join(failures))


if __name__ == '__main__':
    main()
