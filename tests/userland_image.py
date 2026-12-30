"""Exercise both ordinary image recipes with package names as ELF contents."""
from fnmatch import fnmatchcase
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ROOT / 'userspace/programs'
TABLE = ROOT / 'libs/libbreenix/src/layout.tsv'
# The commands that start the selected Rust toolchain.
RUST = sorted((PROGRAMS / 'share/rust').iterdir())
sys.path.insert(0, str(ROOT / 'scripts'))
from devbox.dev_base import WORKSPACES, metadata, programs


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


def own_repositories():
    """The programs that an image has and the development commands do not."""
    yield place('bcrypt-pbkdf')
    yield place('yescrypt-hash')
    yield place('mkfs-breenfs')
    yield place('fsck-breenfs')
    for package in metadata('guskit/app/Cargo.toml', '--no-deps')['packages']:
        for target in package['targets']:
            if 'bin' in target['kind']:
                yield place(target['name'])


def recipe(work, arch):
    # Run the selection, build loop, staging list, and installation without compiling a guest.
    source = (PROGRAMS / 'build.sh').read_text()
    driver = work / 'recipe.sh'
    driver.write_text('set -e\nmkdir "$RELEASE_DIR"\n'
                      'WHOLE_PLAN="$(python3 "$SCRIPT_DIR/build_plan.py")"\nBUILD_PLAN="$WHOLE_PLAN"\n' +
                      source[source.index('# Ordinary seeds'):source.index('# Step 2: Build all')] +
                      'build_programs() { :; }\n'
                      'build_packages() { shift 2; for name; do printf %s "$name" > "$RELEASE_DIR/$name"; done; }\n'
                      'build_guskit() { for name; do case $name in --bin) ;; *) printf %s "$name" > "$RELEASE_DIR/$name" ;; esac; done; }\n' +
                      source[source.index('# Make each call that'):source.index('build_rust_programs() (')] +
                      'build_plan\n' +
                      source[source.index('# Each -p build'):source.index('# Check producer names')] +
                      source[source.index('INSTALLS=()'):source.index('echo "  STD BUILD COMPLETE')])
    # What the stubs above do not build is missing, which the installation only counts here.
    subprocess.run(['bash', driver], cwd=work, stdout=subprocess.DEVNULL, check=True, env=dict(
        os.environ, ARCH=arch, PROJECT_ROOT=str(ROOT), SCRIPT_DIR=str(PROGRAMS), TESTS_DIR=str(work),
        RELEASE_DIR=str(work / 'release')))


def starts_tool(launcher, toolchains):
    """Whether the launcher runs the program of its name in the toolchain that CURRENT names."""
    tool = toolchains / 'one/bin' / launcher.name
    tool.parent.mkdir(parents=True, exist_ok=True)
    (toolchains / 'CURRENT').write_text('one\n')
    tool.write_text(f'#!/bin/sh\necho {launcher.name} "$@"\n')
    tool.chmod(0o755)
    text = launcher.read_text().replace('/opt/breenix/rust', str(toolchains))
    seen = subprocess.run(['sh', '-c', text, launcher.name, 'last word'], capture_output=True, text=True).stdout
    return seen.startswith(launcher.name + ' ') and seen.endswith(' last word\n')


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
            # Both recipes copy these scripts before the layout, and no package builds them.
            (root / 'usr/bin').mkdir(parents=True)
            for script in RUST:
                shutil.copy(script, root / 'usr/bin')
            recipe(work, arch)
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
            extra = installed.difference(paths.values(), (Path('usr/bin') / script.name for script in RUST))
            failures.extend(f'{arch} {script.name}: does not start the {script.name} of the toolchain'
                            for script in RUST if not starts_tool(root / 'usr/bin' / script.name, work / 'rust'))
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
