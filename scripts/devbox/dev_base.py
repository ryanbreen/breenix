"""Build the x86 dev image's btest with the same inputs as bcargo."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

from rust_host_stage import ROOT, sha256


def inputs():
    # The paired builder receives only the Mac executable and its receipt.
    # Bind it to the actual source bytes, including btest's include_str! input.
    files = ['userland/Cargo.toml', 'userland/Cargo.lock', 'libs/libbreenix/src/layout.tsv',
             'scripts/devbox/dev_base.py', 'toolchain/Cargo.toml', 'toolchain/Cargo.lock']
    files += [f'toolchain/rust-host/{stage}/x86_64.json' for stage in ('k5', 'k7', 'e6')]
    for package in ('userland/btest', 'userland/crates/bu-case', 'userland/crates/bu-sys',
                    'toolchain/bld', 'toolchain/bobj'):
        files.append(f'{package}/Cargo.toml')
        files.extend(str(p.relative_to(ROOT)) for p in (ROOT / package / 'src').rglob('*.rs'))
    digest = hashlib.sha256()
    for name in sorted(files):
        digest.update(f'{sha256(ROOT / name)}  {name}\n'.encode())
    return digest.hexdigest()


def build(version, manifest):
    target = 'x86_64-breenix'
    out = ROOT / 'target/dev-base'
    out.mkdir(parents=True, exist_ok=True)
    stamp = inputs()
    if not all(os.environ.get(key) for key in ('BREENIX_MAC_RUSTC', 'BREENIX_MAC_CARGO')):
        raise ValueError('set BREENIX_MAC_RUSTC and BREENIX_MAC_CARGO on the Mac, '
                         'or supply its target/dev-base via BREENIX_DEV_BASE')
    rustc = Path(os.environ['BREENIX_MAC_RUSTC']).resolve()
    cargo = Path(os.environ['BREENIX_MAC_CARGO']).resolve()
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

    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS='-Dwarnings')
    subprocess.run(['cargo', 'build', '--offline', '--locked', '--release', '-p', 'bld',
                    '--bin', 'bld', '--manifest-path', ROOT / 'toolchain/Cargo.toml',
                    '--target-dir', out / 'host'], cwd=ROOT, env=env, check=True)
    flags = [f'--sysroot={version}/sysroot', f'-Clinker={out}/host/release/bld',
             f'-Clink-arg=-T{lib}/linker.ld', f'-Lnative={lib}',
             '-Clink-arg=--allow-multiple-definition', '-Cdefault-linker-libraries=no',
             f'--remap-path-prefix={ROOT}=/breenix-src', '-Dwarnings']
    # Match bcargo's clean environment and offline release profile.
    env = dict(PATH=os.environ['PATH'], HOME=os.environ['HOME'], CARGO_HOME=str(out / 'cargo'),
               RUSTC=str(rustc), RUST_TARGET_PATH=str(spec.parent), CARGO_BUILD_JOBS='4',
               CARGO_ENCODED_RUSTFLAGS='\x1f'.join(flags))
    guest = out / 'guest' / stamp
    subprocess.run([cargo, 'build', '--offline', '--frozen', '--release', '-p', 'btest',
                    '--manifest-path', ROOT / 'userland/Cargo.toml', '--target', spec,
                    '--target-dir', guest], cwd=out, env=env, check=True)
    if stamp != inputs():
        raise ValueError('dev base sources changed during build')
    binary = out / 'btest'
    shutil.copyfile(guest / target / 'release/btest', binary)
    (out / 'btest.sha256').write_text(f'{stamp} {sha256(binary)}\n')
    return binary


def prebuilt(directory):
    binary = directory / 'btest'
    if (directory / 'btest.sha256').read_text() != f'{inputs()} {sha256(binary)}\n':
        raise ValueError('Mac btest differs from its receipt or this checkout')
    return binary
