"""Exercise both ordinary image recipes with package names as ELF contents."""
from fnmatch import fnmatchcase
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ROOT / 'userspace/programs'
TABLE = ROOT / 'libs/libbreenix/src/layout.tsv'
APPLETS = ROOT / 'vendor/busybox/required-applets'
sys.path.insert(0, str(ROOT / 'scripts'))
from devbox.dev_base import programs

# Keep these destinations independent of layout.tsv's /usr/bin fallback.
DESTINATIONS = dict.fromkeys("""
    arch basename bc cat chgrp chmod chown cksum cmp comm cp cut date dc dd df diff
    dirname du echo egrep env expand expr false fgrep find fold grep groups head
    hexdump id install link ln logname ls md5sum mkdir mkfifo mknod mktemp mv nl
    nproc od paste patch printf pwd readlink realpath rev rm rmdir sed seq sha1sum
    sha256sum sha512sum shuf sleep sort split stat sync tac tail tee test touch tr
    tree true truncate tty uname unexpand uniq unlink wc which whoami xargs
    awk bunzip2 bzcat bzip2 chrt dmesg ed fuser hostname hwclock ipcrm ipcs kill
    lscpu lsof more nice pidof pmap ps pwdx renice stty tar taskset top vi watch
    last lastb lastlog mesg nologin pinky users utmpdump w who
""".split(), 'bin')
DESTINATIONS.update(dict.fromkeys(('crond', 'klogd', 'start-stop-daemon', 'syslogd'), 'usr/sbin'))
DESTINATIONS.update(bracket='usr/libexec/breenix', bsshd='usr/sbin',
                    setconsole='usr/sbin', setlogcons='usr/sbin')
BU = Path('usr/libexec/breenix/bu')


def expected():
    metadata = json.loads(subprocess.check_output([
        'cargo', 'metadata', '--locked', '--no-deps', '--format-version=1',
        '--manifest-path', ROOT / 'userland/Cargo.toml'], cwd=ROOT))
    applets = set(APPLETS.read_text().splitlines())
    rules = [row.split() for row in TABLE.read_text().splitlines() if row.startswith('bin ')]
    for package in metadata['packages']:
        # Binary targets in the library crates are test adapters.
        if Path(package['manifest_path']).is_relative_to(ROOT / 'userland/crates'):
            continue
        # So is a command package's program that is only in src/bin, as for the demos.
        if not any('bin' in target['kind'] and Path(target['src_path']).parent.name != 'bin'
                   for target in package['targets']):
            continue
        name = package['name']
        if name in applets and next(row[1] for row in rules if fnmatchcase(name, row[1])) != name:
            raise SystemExit(f'missing explicit layout row for {name}')
        yield name, Path(DESTINATIONS.get(name, 'usr/bin')) / name
    yield 'bu', BU / 'bu'


def bu_names():
    table = (ROOT / 'userland/crates/bu/src/table.rs').read_text()
    return set(re.findall(r'^    \("([^"]+)", ', table, re.M))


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
    dev = {}
    for name, path, mode, gid in programs():
        dev[name] = Path(path).relative_to('/')
        if name in ('write', 'wall') and (mode, gid) != ('2755', 5):
            failures.append(f'dev-base {name}: expected 2755 root:tty')
    for name in sorted(paths.keys() | dev.keys()):
        if dev.get(name) != paths.get(name):
            failures.append(f'dev-base {name}: expected {paths.get(name)}, got {dev.get(name)}')
    for arch in ('aarch64', 'x86_64'):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            root = work / 'image'
            (root / 'etc/breenix').mkdir(parents=True)
            (work / 'libc-busybox.links').write_bytes(APPLETS.read_bytes())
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
