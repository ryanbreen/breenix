#!/usr/bin/env python3
"""Build the libraries that the toolchain's rustc gives to programs written on Breenix.

The host target of the toolchain is <arch>-breenix-hosted: panics unwind, and a backtrace has names and
lines. Its folder is that of any Rust toolchain, where rustc, rustdoc, and clippy-driver look for it:

  lib/rustlib/<arch>-breenix-hosted/target.json   the target, with bld as its linker
  lib/rustlib/<arch>-breenix-hosted/lib           core, alloc, std, proc_macro, test, and what they need,
                                                  libbunwind.a, libc.a for programs, and libc.so for the
                                                  shared objects that rustc loads (procedural macros)

  developer_sysroot.py build --arch ARCH --twin RUSTC --libc libc.a --libc-so libc.so --out DIR
  developer_sysroot.py capture --arch ARCH --tools STAGE --library DIR --bld bld --out DIR

The compiler is the K5 Mac twin, as for the tool target (e6_toolchain.py). std is the hosted pin with the
E6 overlay and toolchain/targets/developer/std-backtrace.patch, which gives gimli to Breenix.

capture puts those libraries, bld, and what `rebuild_hosted_rustc.py k5 ARCH --tools` built (rustc, its
driver, rustdoc, clippy, and rustfmt, in its stage folder) in one folder, laid out as in the toolchain, and
writes their digests to toolchain/rust-host/developer/<arch>.json, from which scripts/devbox/toolchain.py stages.
"""

import argparse
from importlib import import_module
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / 'scripts'), str(ROOT / 'scripts/rust-host')]
from e6_toolchain import RECORDS, sha256  # noqa: E402
from kd_link import prepare_bunwind  # noqa: E402

PATCH = ROOT / 'toolchain/targets/developer/std-backtrace.patch'
TOOL_PROGRAMS = ('rustdoc', 'clippy-driver', 'cargo-clippy', 'rustfmt', 'cargo-fmt')
# A whole library: std, proc_macro, test, the two kinds of panic, and all that they are made of.
CRATES = ('addr2line', 'adler2', 'alloc', 'cfg_if', 'compiler_builtins', 'core', 'getopts', 'gimli', 'hashbrown',
          'libc', 'memchr', 'miniz_oxide', 'object', 'panic_abort', 'panic_unwind', 'proc_macro', 'rustc_demangle',
          'rustc_literal_escaper', 'rustc_std_workspace_alloc', 'rustc_std_workspace_core',
          'rustc_std_workspace_std', 'std', 'std_detect', 'test', 'unicode_width', 'unwind')
C_LIBRARIES = ('libbunwind.a', 'libc.a', 'libc.so')


def triple(arch):
    return f'{arch}-breenix-hosted'


def require_whole(arch, names):
    """Refuse a library, given by its files' names below the root of the toolchain, that lacks a part."""
    folder = f'lib/rustlib/{triple(arch)}'
    names = set(names)
    lacking = [name for name in ('target.json', *(f'lib/{name}' for name in C_LIBRARIES))
               if f'{folder}/{name}' not in names]
    for crate in CRATES:
        found = [name for name in names if re.fullmatch(rf'{folder}/lib/lib{crate}-[0-9a-f]+\.rlib', name)]
        if len(found) > 1:
            raise ValueError(f'{triple(arch)}: more than one library {crate}')
        if not found:
            lacking.append(crate)
    if lacking:
        raise ValueError(f'{triple(arch)}: the library lacks {", ".join(lacking)}')


def target(arch):
    """The hosted target, as a developer's rustc needs it."""
    spec = json.loads((ROOT / f'{triple(arch)}.json').read_text())
    spec.update({
        'linker': 'bld',
        'linker-flavor': 'gnu-lld',
        # One std serves programs and the shared objects that rustc loads.
        'relocation-model': 'pic',
        # bld has the script for programs itself (toolchain/bld/src/hosted.ld). rustc would give one that is
        # here to a cdylib too, for which it is not.
        # Programs are static. A procedural macro is never crt-static, and takes libc.so.
        'crt-static-respected': True,
        'crt-static-default': True,
        'crt-static-allows-dylibs': True,
        # libc.a and compiler_builtins both have memcpy and its like.
        'pre-link-args': {'gnu-lld': ['--allow-multiple-definition']},
        # The C library has _start, for a program without std too.
        'late-link-args': {'gnu-lld': ['-lc']},
        'emit-debug-gdb-scripts': False,
    })
    return (json.dumps(spec, indent=2) + '\n').encode()


def build(arch, twin, libc, libc_so, out):
    k5 = json.loads((RECORDS / 'k5' / f'{arch}.json').read_text())
    if sha256(twin) != k5['mac_rustc_sha256']:
        raise ValueError(f'{twin} is not the K5 Mac twin recorded in k5/{arch}.json')
    if out.exists() or out.is_symlink():
        raise ValueError(f'output already exists: {out}')
    out.parent.mkdir(parents=True, exist_ok=True)
    stage = import_module('stage-e6-sysroot')
    commit = tomllib.loads((ROOT / 'rust-fork.toml').read_text())['hosted']['commit']
    library = Path(subprocess.check_output([ROOT / 'scripts/rust-fork.sh', 'e6-library'], text=True).strip())
    name = triple(arch)
    with tempfile.TemporaryDirectory(prefix='.developer-sysroot-', dir=out.parent) as directory:
        work = Path(directory).resolve()
        (work / 'libs').symlink_to(ROOT / 'libs', target_is_directory=True)
        fork = work / 'rust-fork'
        shutil.copytree(library.parent.with_name(library.parent.name + '-hosted'), fork)
        subprocess.run(['git', 'apply', '--no-index', PATCH], cwd=fork / 'library', check=True)
        result = work / 'result'
        rustlib = result / 'lib/rustlib' / name
        lib = rustlib / 'lib'
        lib.mkdir(parents=True)
        (rustlib / 'target.json').write_bytes(target(arch))
        targets = work / 'targets'
        targets.mkdir()
        shutil.copyfile(rustlib / 'target.json', targets / f'{name}.json')

        crate = work / 'probe'
        (crate / 'src').mkdir(parents=True)
        (crate / 'src/lib.rs').write_text('#![no_std]\n')
        # A program with panic = "abort" takes panic_abort, which must be of that kind itself.
        (crate / 'Cargo.toml').write_text(
            'cargo-features = ["profile-rustflags"]\n'
            '[package]\nname = "developer-sysroot"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n\n'
            '[profile.release.package.panic_abort]\nrustflags = ["-Cpanic=abort"]\n')
        env = stage.clean_environment(work)
        cargo = subprocess.check_output(['rustup', 'which', 'cargo'], env=env, text=True).strip()
        flags = ['-Dwarnings', '-Cembed-bitcode=yes', '-Cdebuginfo=1',
                 f'-Cmetadata=breenix_developer_{sha256(rustlib / "target.json")}_{commit}_{sha256(PATCH)}',
                 # The last that matches wins. The names are those of Rust's own distribution.
                 f'--remap-path-prefix={ROOT}=/breenix', f'--remap-path-prefix={work}=/breenix',
                 f'--remap-path-prefix={fork}=/rustc/{commit}',
                 f'--remap-path-prefix={work / "cargo-home/registry/src"}=/rust/deps']
        env.update(RUSTC=str(twin), RUST_TARGET_PATH=str(targets), __CARGO_TESTS_ONLY_SRC_ROOT=str(fork / 'library'),
                   CARGO_ENCODED_RUSTFLAGS='\x1f'.join(flags))
        subprocess.run([cargo, 'build', '--release', '--target', name, '--target-dir', work / 'target',
                        '-Zbuild-std=std,panic_abort,panic_unwind,proc_macro,test',
                        '-Zbuild-std-features=backtrace,compiler-builtins-mem,panic-unwind'],
                       cwd=crate, env=dict(env, CARGO_PROFILE_RELEASE_PANIC='unwind'), check=True)
        for rlib in sorted((work / 'target' / name / 'release/deps').glob('lib*.rlib')):
            if not rlib.name.startswith('libdeveloper_sysroot-'):
                shutil.copyfile(rlib, lib / rlib.name)

        shutil.copytree(ROOT / 'libs/bunwind', work / 'bunwind', ignore=shutil.ignore_patterns('target'))
        # The archive has a core of its own, so that its place among a link's inputs does not matter.
        subprocess.run([cargo, 'build', '--locked', '--release', '--lib', '--target', name,
                        '--target-dir', work / 'target/bunwind', '-Zbuild-std=core,compiler_builtins',
                        '-Zbuild-std-features=compiler-builtins-mem'], cwd=work / 'bunwind', env=env, check=True)
        tools = subprocess.check_output(['rustc', '--print', 'sysroot'], env=env, text=True).strip()
        lld, = Path(tools).glob('lib/rustlib/*-apple-darwin/bin/gcc-ld/ld.lld')
        prepare_bunwind(lib, lld, archive=work / 'target/bunwind' / name / 'release/libbunwind.a')
        shutil.copyfile(libc, lib / 'libc.a')
        shutil.copyfile(libc_so, lib / 'libc.so')
        require_whole(arch, (str(path.relative_to(result)) for path in result.rglob('*')))
        for path in result.rglob('*'):
            path.chmod(0o755 if path.is_dir() else 0o644)
        result.rename(out)
    return out


def capture(arch, tools, library, bld, out):
    """Put the tools, the libraries, and bld in `out`, and record their digests. Return the record's path."""
    k5 = json.loads((RECORDS / 'k5' / f'{arch}.json').read_text())
    driver, = (tools / 'lib').glob('librustc_driver-*.so')
    rustlib = Path('lib/rustlib') / triple(arch)
    files = {f'bin/{name}': tools / 'bin' / name for name in ('rustc', *TOOL_PROGRAMS)}
    files[f'lib/{driver.name}'] = driver
    files.update({str(path.relative_to(library)): path for path in (library / rustlib).rglob('*')
                  if path.is_file() and path.parent.name != 'bin'})
    files[str(rustlib / 'bin/bld')] = bld
    require_whole(arch, files)
    if out.exists() or out.is_symlink():
        raise ValueError(f'output already exists: {out}')
    for name, source in files.items():
        (out / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, out / name)
    record = RECORDS / 'developer' / f'{arch}.json'
    record.parent.mkdir(exist_ok=True)
    record.write_text(json.dumps({
        'arch': arch, 'fork_commit': k5['fork_commit'], 'driver': driver.name,
        'patch_sha256': sha256(PATCH), 'files_sha256': {name: sha256(out / name) for name in files},
    }, indent=2, sort_keys=True) + '\n')
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest='command', required=True)
    for command, function, names in (('build', build, ('twin', 'libc', 'libc-so', 'out')),
                                     ('capture', capture, ('tools', 'library', 'bld', 'out'))):
        sub = commands.add_parser(command)
        sub.add_argument('--arch', choices=('x86_64', 'aarch64'), required=True)
        for name in names:
            sub.add_argument(f'--{name}', type=Path, required=True)
        sub.set_defaults(function=function, names=names)
    args = parser.parse_args()
    try:
        print(args.function(args.arch, *(getattr(args, name.replace('-', '_')).absolute() for name in args.names)))
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'{parser.prog}: {error}\n')


if __name__ == '__main__':
    main()
