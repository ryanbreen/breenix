"""Exercise both ordinary image recipes with package names as ELF contents."""
from fnmatch import fnmatchcase
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ROOT / 'userspace/programs'
TABLE = ROOT / 'libs/libbreenix/src/layout.tsv'
sys.path.insert(0, str(ROOT / 'scripts'))
from devbox.dev_base import WORKSPACES, metadata, programs

BU = Path('usr/libexec/breenix/bu')


def place(name):
    # The first row whose pattern matches a program places it.
    rules = [row.split() for row in TABLE.read_text().splitlines() if row.startswith('bin ')]
    destination = next((row[2] for row in rules if fnmatchcase(name, row[1])), None)
    if destination is None:
        raise SystemExit(f'missing layout row for {name}')
    return name, Path(destination) / name


def expected():
    packages = [package for workspace in WORKSPACES
                for package in metadata(f'{workspace}/Cargo.toml', '--no-deps')['packages']]
    for package in packages:
        # Binary targets in the library crates are test adapters.
        if Path(package['manifest_path']).is_relative_to(ROOT / 'userland/crates'):
            continue
        # So is a command package's program that is only in src/bin, as for the demos.
        if not any('bin' in target['kind'] and Path(target['src_path']).parent.name != 'bin'
                   for target in package['targets']):
            continue
        name = package['name']
        if name == 'init':
            continue  # PID 1 holds this command's library (scripts/userland_programs.py).
        yield place(name)
    yield 'bu', BU / 'bu'


def own_repositories():
    """The programs that an image has and the development commands do not."""
    yield place('bcrypt-pbkdf')
    for package in metadata('guskit/app/Cargo.toml', '--no-deps')['packages']:
        for target in package['targets']:
            if 'bin' in target['kind']:
                yield place(target['name'])


def bu_names():
    table = (ROOT / 'userland/crates/bu/src/table.rs').read_text()
    return set(re.findall(r'^    \("([^"]+)", ', table, re.M))


def recipe(work, arch):
    # Run the selection, build loop and staging list without compiling a guest.
    source = (PROGRAMS / 'build.sh').read_text()
    driver = work / 'recipe.sh'
    driver.write_text('set -e\n'
                      'WHOLE_PLAN="$(python3 "$SCRIPT_DIR/build_plan.py")"\nBUILD_PLAN="$WHOLE_PLAN"\n' +
                      source[source.index('# Ordinary seeds'):source.index('# Step 2: Build all')] +
                      'build_programs() { :; }\n'
                      'build_packages() { shift 2; for name; do touch "$TESTS_DIR/$name.built"; done; }\n'
                      'build_guskit() { for name; do case $name in --bin) ;; *) touch "$TESTS_DIR/$name.built" ;; esac; done; }\n' +
                      source[source.index('# Make each call that'):source.index('build_rust_programs() (')] +
                      'build_plan\n' +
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
    dev = {}
    for name, path, mode, gid in programs():
        dev[name] = Path(path).relative_to('/')
        if name in ('write', 'wall') and (mode, gid) != ('2755', 5):
            failures.append(f'dev-base {name}: expected 2755 root:tty')
    for name in sorted(paths.keys() | dev.keys()):
        if dev.get(name) != paths.get(name):
            failures.append(f'dev-base {name}: expected {paths.get(name)}, got {dev.get(name)}')
    paths.update(own_repositories())
    for arch in ('aarch64', 'x86_64'):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            root = work / 'image'
            (root / 'etc/breenix').mkdir(parents=True)
            recipe(work, arch)
            (work / 'bu-names.db').write_text('\n'.join(sorted(bu_names())) + '\n')
            subprocess.run(['sh', ROOT / 'scripts/install-layout.sh', root, work, TABLE],
                           env=dict(os.environ, BREENIX_EXT2_OWNERS=str(work / 'owners')), check=True)
            owners = (work / 'owners').read_text(errors='surrogateescape').splitlines()
            for name in ('write', 'wall'):
                path = root / 'usr/bin' / name
                if f'0:5\t{path}' not in owners or path.stat().st_mode & 0o7777 != 0o2755:
                    failures.append(f'{arch} {name}: expected 2755 root:tty')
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
            # Guest commands are in the table as well as the portable ones.
            links = {p.name for p in (root / BU).iterdir() if p.is_symlink() and os.readlink(p) == 'bu'}
            if links != bu_names():
                failures.append(f'{arch} bu links differ: {" ".join(sorted(links ^ bu_names()))}')
            else:
                print(arch, 'linked', len(links), 'names to bu')
    if failures:
        raise SystemExit('\n'.join(failures))


if __name__ == '__main__':
    main()
