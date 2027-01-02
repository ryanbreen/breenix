#!/usr/bin/env python3
"""Record and verify which sources produced the installed userspace ELFs.

userspace/programs/build.sh writes the manifest after it installs every
binary. A consumer that accepts prebuilt userspace (BREENIX_USERSPACE_PREBUILT=1)
checks it, so ELFs from older sources, a missing binary or an extra one are
refused instead of packed.

The manifest also records the E6 generation the ELFs were linked in: the
producers' expected inventory, the digests of the canonical target files, which
must equal the E6 targets, and the digests of the libc archives, which must
define the E6 startup symbol. write refuses an expected ELF that is missing, a
legacy target or a legacy archive. check refuses the same, and an archive that
changed after the ELFs were linked. The x86-64 commands that build.sh takes from the
development toolchain (scripts/devbox/dev_base.py) link that toolchain's own E6 archive,
not one of these. write records that toolchain, and check then refuses the ELFs unless
BREENIX_E6_DEVBOX is set: only an image that holds the toolchain takes its commands.

  userspace-manifest.py write --arch x86_64|aarch64 [--toolchain ID] --expected NAME...
  userspace-manifest.py check --arch x86_64|aarch64 [--disk IMAGE] [--generation-record FILE]

--disk also refuses a disk image packed before the installed userspace last
changed. --generation-record writes the checked arch, generation, and Wonderland and Gus Kit commits, which the
seed builders install at /usr/lib/breenix/userspace-generation.json for suite
staging (scripts/toolchain-image.py). The manifest is rewritten only when its content changes, so its
modification time marks the last userspace change.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

from userspace_generation import require_e6_libc, require_legacy

ROOT = Path(__file__).resolve().parent.parent
MANIFEST = '.userspace-manifest.json'
# Ignored by git, but still inputs of the build.
LOCKFILES = ('userspace/programs/Cargo.lock', 'libs/libbreenix-libc/Cargo.lock')
# The build of C programs against Breenix's own C library (the libc suite and utilities).
C_BUILD = ('scripts/breenix-cc', 'scripts/libc-symbol-audit.py', 'scripts/libc-clean-archive.py',
           'x86_64-breenix-c.json')
E6_TARGETS = 'toolchain/targets/e6'
# The worktree that the links userland and libs/libvt lead to.
WONDERLAND = ROOT / 'build/wonderland'
# The worktree that the link guskit leads to.
GUSKIT = ROOT / 'build/guskit'
# The worktree that the link breengel leads to, and through it a link of libs for each library that draws.
BREENGEL = ROOT / 'build/breengel'


def elf_dir(arch):
    directory = ROOT / 'userspace/programs'
    return directory / 'aarch64' if arch == 'aarch64' else directory


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fingerprint(arch):
    def listed(folder, *paths):
        names = subprocess.check_output(['git', '-C', str(folder), 'ls-files', '-z', '--cached', '--others',
                                         '--exclude-standard', '--', *paths])
        return {os.fsdecode(name) for name in names.split(b'\0') if name}
    # mkfs.breenfs and fsck.breenfs are built of the kernel's BreenFS (tools/breenfs/src/sources.rs).
    breenfs = ('tools/breenfs', 'kernel/src/fs/breenfs', 'kernel/src/block', 'kernel/src/random/siphash.rs')
    names = listed(ROOT, 'userspace', 'userland', 'libs', *breenfs, 'bcrypt-pbkdf.toml', 'yescrypt-hash.toml',
                   'rust-toolchain.toml', f'{arch}-breenix.json',
                   f'{arch}-breenix-hosted.json', f'{E6_TARGETS}/*.json', f'{E6_TARGETS}/*.patch',
                   'toolchain/corpus/cases', *C_BUILD)
    if WONDERLAND.exists():
        # Cargo adds the libraries of Breenix's libbreenix to its lock file.
        names |= listed(WONDERLAND, 'userland', 'libs/libvt') - {'userland/Cargo.lock'}
    if GUSKIT.exists():
        names |= {f'guskit/{name}' for name in listed(GUSKIT, 'app', 'libs')}
    if BREENGEL.exists():
        names |= {f'breengel/{name}' for name in listed(BREENGEL, 'crates', 'breenix')}
    names.update(name for name in LOCKFILES if (ROOT / name).is_file())
    result = hashlib.sha256(f'breenix-userspace-v1\0{arch}\0'.encode())
    for name in sorted(names):
        path = ROOT / name
        if name.endswith('.elf') or Path(name).name == MANIFEST or not path.is_file():
            continue
        result.update(name.encode() + b'\0' + path.read_bytes() + b'\0')
    return result.hexdigest()


def inventory(arch):
    directory = elf_dir(arch)
    inputs = sorted(directory.glob('*.elf'))
    require_legacy(directory, *inputs)
    return {path.name: digest(path) for path in inputs}


def target_names(arch):
    return [f'{arch}-breenix', f'{arch}-breenix-hosted', *(['x86_64-breenix-c'] if arch == 'x86_64' else [])]


def libc_archives(arch):
    # Rust programs link the ordinary archive. x86 C programs link the C target's.
    return [f'libs/libbreenix-libc/target/{name}/release/libc.a'
            for name in [f'{arch}-breenix', *(['x86_64-breenix-c'] if arch == 'x86_64' else [])]]


def generation(arch, recorded=None):
    """The E6 inputs of this checkout: refuse a legacy target or libc archive.

    With the manifest's recorded archives, an archive that is absent keeps its recorded
    digest: the metal gate mounts libc's target directory only while build.sh runs, and
    write verified each archive. An archive that is present must still match.
    """
    targets = {}
    for name in target_names(arch):
        canonical, staged = ROOT / f'{name}.json', ROOT / E6_TARGETS / f'{name}.json'
        if json.loads(canonical.read_text()) != json.loads(staged.read_text()):
            raise ValueError(f'{canonical.name} is not the E6 target {staged.relative_to(ROOT)}')
        targets[name] = digest(canonical)
    archives = {}
    for name in libc_archives(arch):
        path = ROOT / name
        if not path.is_file() and recorded and name in recorded:
            archives[name] = recorded[name]
            continue
        if not path.is_file():
            raise ValueError(f'missing libc input {name}')
        data = require_e6_libc(name, path.read_bytes())
        archives[name] = hashlib.sha256(data).hexdigest()
    return {'name': 'e6', 'targets': targets, 'libc': archives}


def omitted(expected, elfs):
    return sorted(f'{name}.elf' for name in expected if f'{name}.elf' not in elfs)


def commit(folder):
    if folder.exists():
        return subprocess.check_output(['git', '-C', str(folder), 'rev-parse', 'HEAD'], text=True).strip()


def write(arch, expected, toolchain=None):
    expected = sorted(set(expected))
    elfs = inventory(arch)
    missing = omitted(expected, elfs)
    if missing:
        raise ValueError(f'expected {arch} ELFs are missing: {", ".join(missing)}')
    text = json.dumps(dict(arch=arch, sources=fingerprint(arch), elfs=elfs, expected=expected,
                           generation=generation(arch), toolchain=toolchain,
                           wonderland=commit(WONDERLAND), guskit=commit(GUSKIT), breengel=commit(BREENGEL)),
                      indent=1, sort_keys=True) + '\n'
    path = elf_dir(arch) / MANIFEST
    if not path.is_file() or path.read_text() != text:
        path.write_text(text)
    return 0


def check(arch, disk):
    path = elf_dir(arch) / MANIFEST
    rebuild = f'rebuild with userspace/programs/build.sh --arch {arch}'
    if not path.is_file():
        return f'no userspace manifest at {path}; {rebuild}'
    manifest = json.loads(path.read_text())
    if manifest.get('arch') != arch:
        return f'{path} records {manifest.get("arch")}, not {arch}; {rebuild}'
    if manifest.get('toolchain') and not os.environ.get('BREENIX_E6_DEVBOX'):
        return (f'the installed commands are those of the development toolchain {manifest["toolchain"]}; '
                f'set BREENIX_E6_DEVBOX for an image that holds it, or, without it, {rebuild}')
    if manifest.get('sources') != fingerprint(arch):
        return f'userspace sources changed since the installed {arch} ELFs were built; {rebuild}'
    recorded, actual = manifest.get('elfs', {}), inventory(arch)
    if recorded != actual:
        names = sorted(name for name in recorded.keys() | actual.keys()
                       if recorded.get(name) != actual.get(name))
        return f'installed {arch} ELFs differ from the last build ({", ".join(names)}); {rebuild}'
    missing = omitted(manifest.get('expected') or [], actual)
    if 'expected' not in manifest or missing:
        return f'the {arch} build omitted expected ELFs ({", ".join(missing) or "no inventory"}); {rebuild}'
    current = generation(arch, (manifest.get('generation') or {}).get('libc'))
    if manifest.get('generation') != current:
        recorded = manifest.get('generation') or {}
        names = sorted(name for kind in ('targets', 'libc')
                       for name in recorded.get(kind, {}).keys() | current[kind].keys()
                       if recorded.get(kind, {}).get(name) != current[kind].get(name))
        return (f'E6 generation inputs changed after the {arch} ELFs were linked '
                f'({", ".join(names) or "no generation record"}); {rebuild}')
    if disk is not None:
        require_legacy(disk)
        if not disk.is_file():
            return f'no disk image at {disk}'
        if disk.stat().st_mtime < path.stat().st_mtime:
            return f'{disk} was packed before the installed {arch} userspace last changed'
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('operation', choices=('write', 'check'))
    parser.add_argument('--arch', choices=('x86_64', 'aarch64'), required=True)
    parser.add_argument('--disk', type=Path)
    parser.add_argument('--generation-record', type=Path,
                        help='check: write the checked arch, generation, and Wonderland and Gus Kit commits here for the seed')
    parser.add_argument('--expected', nargs='+', default=[],
                        help='write: the ELF names (without .elf) the producers install')
    parser.add_argument('--toolchain', help='write: the development toolchain whose commands are installed')
    args = parser.parse_args()
    if args.operation == 'write' and not args.expected:
        parser.error('write needs the producers\' --expected inventory')
    try:
        if args.operation == 'write':
            return write(args.arch, args.expected, args.toolchain)
        error = check(args.arch, args.disk)
    except ValueError as failure:
        error = str(failure)
    if error:
        print(f'ERROR: {error}', file=sys.stderr)
        return 1
    if args.generation_record is not None:
        manifest = json.loads((elf_dir(args.arch) / MANIFEST).read_text())
        args.generation_record.write_text(json.dumps(
            dict(arch=args.arch, generation=manifest['generation'], wonderland=manifest['wonderland'],
                 guskit=manifest['guskit'], breengel=manifest['breengel']), indent=1, sort_keys=True) + '\n')
    print(f'Prebuilt {args.arch} userspace matches its sources')
    return 0


if __name__ == '__main__':
    sys.exit(main())
