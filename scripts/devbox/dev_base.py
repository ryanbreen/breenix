"""Build the x86 dev image's userland with the same inputs as bcargo."""

from fnmatch import fnmatchcase
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

from rust_host_stage import ROOT, sha256
from userland_programs import program_name

sys.path.insert(0, str(ROOT / 'userspace/programs'))
from build_plan import metadata, userland_calls

# The durable home of the pinned Mac twins: pinned-inputs holds files named by their
# SHA-256, and toolchain/ holds the compiler closure extracted from its stored archive.
STORE = Path.home() / '.local/share/breenix'


def members():
    workspace = ROOT / 'userland'
    for member in tomllib.loads((workspace / 'Cargo.toml').read_text())['workspace']['members']:
        yield workspace / member


def programs():
    rules = [line.split() for line in (ROOT / 'libs/libbreenix/src/layout.tsv').read_text().splitlines()
             if line.startswith('bin ')]
    for directory in members():
        name = program_name(directory / 'Cargo.toml')
        if name is None:
            continue
        for _, pattern, dest, mode, gid in rules:
            if fnmatchcase(name, pattern):
                yield name, f'/{dest}/{name}', mode, int(gid)
                break
        else:
            raise ValueError(f'no binary layout for {name}')


def inputs():
    # The paired builder receives the Mac executables and their receipts.
    # Bind it to the actual source bytes, including btest's include_str! input.
    files = ['userland/Cargo.toml', 'userland/Cargo.lock', 'libs/libbreenix/src/layout.tsv',
             'scripts/devbox/dev_base.py', 'scripts/userland_programs.py', 'userspace/programs/build_plan.py',
             'toolchain/Cargo.toml', 'toolchain/Cargo.lock', 'rust-fork.toml']
    files += ['userland/btest/bootstrap/bcargo', 'userland/btest/bootstrap/workspace.sh']
    files += [f'toolchain/rust-host/{stage}/x86_64.json' for stage in ('k5', 'k7', 'e6')]
    files.append('toolchain/rust-host/devbox-mac.json')
    packages = [*members(), ROOT / 'toolchain/bld', ROOT / 'toolchain/bobj']
    packages.extend(ROOT / 'libs' / name for name in ('libbreenix', 'input-abi', 'gpu-abi', 'breengel-abi'))
    for package in packages:
        files.append(str((package / 'Cargo.toml').relative_to(ROOT)))
        files.extend(str(p.relative_to(ROOT)) for p in (package / 'src').rglob('*') if p.is_file())
    digest = hashlib.sha256()
    for name in sorted(files):
        digest.update(f'{sha256(ROOT / name)}  {name}\n'.encode())
    return digest.hexdigest()


def sources():
    """The SHA-256 of each file that the linker or a program can be compiled from."""
    found = {}
    for top in ('userland', 'libs', 'toolchain/bld', 'toolchain/bobj', 'toolchain/elfcheck'):
        for directory, below, names in os.walk(ROOT / top):
            below[:] = [name for name in below if name != 'target']
            for name in names:
                path = Path(directory, name)
                if path.is_file():
                    found[str(path.relative_to(ROOT))] = sha256(path)
    return found


def save(record, digests):
    draft = record.with_suffix('.tmp')
    draft.write_text(json.dumps(digests, indent=0) + '\n')
    draft.replace(record)


def show_changes(out):
    """Give each source that differs from the last build's a new time, and return what this build reads.

    Cargo compares times, not bytes. A file put back from a copy that kept its old time
    would otherwise leave the programs that were built from the bytes it replaced.
    """
    record = out / 'sources.json'
    digests = sources()
    if record.is_file():
        built = json.loads(record.read_text())
        for name, digest in digests.items():
            if built.get(name) != digest:
                os.utime(ROOT / name)
    else:
        # Nothing says what these were built from.
        for outputs in ('.host', 'guest'):
            shutil.rmtree(out / outputs, ignore_errors=True)
    # Before Cargo runs, because a build that fails also leaves outputs.
    save(record, digests)
    return digests


def mac_twins():
    """Return the pinned Mac rustc and Cargo.

    BREENIX_MAC_RUSTC and BREENIX_MAC_CARGO select them. Otherwise Cargo is the store's
    copy named by the K7 pin, and rustc runs from the K5 closure archive named by
    devbox-mac.json, extracted once beside the store. The caller checks both digests.
    """
    rustc, cargo = os.environ.get('BREENIX_MAC_RUSTC'), os.environ.get('BREENIX_MAC_CARGO')
    records = ROOT / 'toolchain/rust-host'

    def stored(digest, record):
        path = STORE / 'pinned-inputs' / digest
        if not path.is_file() or sha256(path) != digest:
            raise ValueError(f'{path} is missing or differs from {record}; set BREENIX_MAC_RUSTC '
                             'and BREENIX_MAC_CARGO, or supply its target/dev-base via BREENIX_DEV_BASE')
        return path

    if not cargo:
        pin = json.loads((records / 'k7/x86_64.json').read_text())['mac_cargo_sha256']
        cargo = stored(pin, 'k7/x86_64.json')
    if not rustc:
        closure = json.loads((records / 'devbox-mac.json').read_text())['mac_rustc_closure_sha256']
        tree = STORE / 'toolchain/k5-mac' / closure
        if not tree.is_dir():
            archive = stored(closure, 'devbox-mac.json')
            tree.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(dir=tree.parent) as draft:
                with tarfile.open(archive) as tar:
                    tar.extractall(Path(draft) / 'tree', filter='data')
                (Path(draft) / 'tree').replace(tree)
        rustc = tree / 'bin/rustc'
    return Path(rustc).resolve(), Path(cargo).resolve()


def require_pinned_std():
    built = json.loads((ROOT / 'toolchain/rust-host/e6/x86_64.json').read_text())['fork']['commit']
    pinned = tomllib.loads((ROOT / 'rust-fork.toml').read_text())['commit']
    if built != pinned:
        raise ValueError(f'the x86-64 Rust library is commit {built[:8]}, but rust-fork.toml pins {pinned[:8]}. '
                         'Run e6_toolchain.py capture and record, then toolchain.py stage, as '
                         '"Move the x86-64 Rust library" in scripts/devbox/README.md shows')


def build(version, manifest):
    require_pinned_std()
    target = 'x86_64-breenix'
    out = ROOT / 'target/dev-base'
    out.mkdir(parents=True, exist_ok=True)
    stamp = inputs()
    rustc, cargo = mac_twins()
    for path, stage, key in ((rustc, 'k5', 'mac_rustc_sha256'), (cargo, 'k7', 'mac_cargo_sha256')):
        record = ROOT / 'toolchain/rust-host' / stage / 'x86_64.json'
        if sha256(path) != json.loads(record.read_text())[key]:
            raise ValueError(f'{path} differs from {stage} Mac twin')
    # Only the manifest crosses into a paired builder. On the Mac check
    # the actual link inputs before letting rustc choose an rlib.
    lib = version / 'lib'
    spec = version / 'targets' / f'{target}.json'
    rlibs = version / 'sysroot/lib/rustlib' / target / 'lib'
    files = manifest['files']
    expected = {version / name for name in files if name.startswith(f'sysroot/lib/rustlib/{target}/lib/')}
    if set(rlibs.iterdir()) != expected:
        raise ValueError('unexpected tool sysroot contents')
    for path in (spec, lib / 'libc.a', lib / 'linker.ld', *expected):
        if sha256(path) != files[str(path.relative_to(version))]['sha256']:
            raise ValueError(f'{path} differs from the pinned toolchain')

    building = show_changes(out)
    # Keep the native linker build outside the guest command namespace.
    linker_target = out / '.host'
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS='-Dwarnings')
    subprocess.run(['cargo', 'build', '--offline', '--locked', '--release', '-p', 'bld',
                    '--bin', 'bld', '--manifest-path', ROOT / 'toolchain/Cargo.toml',
                    '--target-dir', linker_target], cwd=ROOT, env=env, check=True)
    linker = linker_target / 'release/bld'
    flags = [f'--sysroot={version}/sysroot', f'-Clinker={linker}',
             f'-Clink-arg=-T{lib}/linker.ld', f'-Lnative={lib}',
             '-Clink-arg=--allow-multiple-definition', '-Cdefault-linker-libraries=no',
             f'--remap-path-prefix={ROOT}=/breenix-src', '-Dwarnings']
    # Match bcargo's clean environment and offline release profile.
    env = dict(PATH=os.environ['PATH'], HOME=os.environ['HOME'], CARGO_HOME=str(out / 'cargo'),
               RUSTC=str(rustc), RUST_TARGET_PATH=str(spec.parent), CARGO_TERM_COLOR='never')
    if jobs := os.environ.get('CARGO_BUILD_JOBS'):
        env['CARGO_BUILD_JOBS'] = jobs
    # Cargo finds what a changed source reaches (show_changes), but does not see a changed linker.
    guest = out / 'guest' / sha256(linker)
    # btest install builds one package at a time. Packages that agree on the features of
    # what they share build the same programs in one call.
    # Cargo compiles everything again in a workspace at another path, so each build uses this one.
    view = out / 'dev-base-workspace'
    shutil.rmtree(view, ignore_errors=True)
    view.mkdir()
    try:
        subprocess.run(['/bin/sh', ROOT / 'userland/btest/bootstrap/workspace.sh',
                        ROOT / 'userland', view], check=True)
        # rustc can embed the absolute path of an inlined panic location.
        env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join([*flags, f'--remap-path-prefix={view}=/breenix-src'])
        packages = metadata('userland/Cargo.toml', '--locked')['packages']
        for _, names in userland_calls(packages, [name for name, _, _, _ in programs()]):
            subprocess.run([cargo, 'build', '--offline', '--frozen', '--release',
                            *(f'--package={name}' for name in names),
                            '--manifest-path', view / 'Cargo.toml', '--target', spec,
                            '--target-dir', guest], cwd=out, env=env, check=True)
            for name in names:
                binary = out / name
                shutil.copyfile(guest / target / 'release' / name, binary)
                if view.name.encode() in binary.read_bytes():
                    raise ValueError(f'{name} embeds the temporary workspace path')
                (out / f'{name}.sha256').write_text(f'{stamp} {sha256(binary)}\n')
    finally:
        shutil.rmtree(view)
        # Cargo may have read either version of a file that changed meanwhile.
        if (after := sources()) != building:
            save(out / 'sources.json', {name: digest for name, digest in after.items()
                                        if building.get(name) == digest})
    if stamp != inputs():
        raise ValueError('dev base sources changed during build')
    return out


def prebuilt(directory, name='btest', stamp=None):
    binary = directory / name
    if (directory / f'{name}.sha256').read_text() != f'{stamp or inputs()} {sha256(binary)}\n':
        raise ValueError(f'Mac {name} differs from its receipt or this checkout')
    return binary
