#!/usr/bin/env python3
"""Capture the E6 tool target of the hosted Rust toolchain and record its pins.

The hosted compiler (K5) reads rlibs only from its own compiler build: rlibs
from the pinned nightly fail with E0514. So the E6 tool target's std is built by
the K5 Mac twin, the compiler toolchain/rust-host/k5/<arch>.json records as
mac_rustc_sha256, through scripts/stage-e6-sysroot.py and the overlaid fork
snapshot. The captured directory holds what the hosted toolchain stages for
the tool target:

  sysroot/lib/rustlib/<arch>-breenix/lib/*.rlib   the twin-built E6 std
  lib/tools/libc.a, lib/tools/linker.ld            the E6 static link inputs

  e6_toolchain.py capture --arch ARCH --twin RUSTC --out DIR
  e6_toolchain.py record --arch ARCH --capture DIR [--kd DIR --bld DIR]

record writes toolchain/rust-host/e6/<arch>.json: the compiler, fork pins and
overlay, the target digests, every captured file's SHA-256 and, for x86-64,
the E6 devbox bld and runtime. The consumers (rust_host_stage.py and
scripts/devbox/toolchain.py) pin the tool target from this record instead of
the legacy K5 sysroot, K6 tool inputs and K7 target digests, which stay for the
K6 link replay of the compiler itself. The hosted target and the compiler,
driver and Cargo are unchanged.
"""

import argparse
from importlib import import_module
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
RECORDS = ROOT / 'toolchain/rust-host'
TARGETS = ROOT / 'toolchain/targets/e6'
OVERLAY = TARGETS / 'std-thread-stack-min.patch'
DEFAULT_CAPTURE = Path.home() / 'Library/Caches/breenix-e25/e6'
E6_LIBC_SYMBOL = '__breenix_init_auxv'


def sha256(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def record_path(arch):
    return RECORDS / 'e6' / f'{arch}.json'


def default_capture(arch):
    return DEFAULT_CAPTURE / arch


def load(arch):
    return json.loads(record_path(arch).read_text())


def tool_sysroot(arch):
    return f'lib/rustlib/{arch}-breenix/lib'


def target_files(arch):
    return [f'{arch}-breenix.json', f'{arch}-breenix-hosted.json']


def capture(arch, twin, out):
    k5 = json.loads((RECORDS / 'k5' / f'{arch}.json').read_text())
    if sha256(twin) != k5['mac_rustc_sha256']:
        raise ValueError(f'{twin} is not the K5 Mac twin recorded in k5/{arch}.json')
    for name in target_files(arch):
        if (ROOT / name).read_bytes() != (TARGETS / name).read_bytes():
            raise ValueError(f'{name} is not the E6 target {TARGETS.relative_to(ROOT) / name}')
    libc = ROOT / f'libs/libbreenix-libc/target/{arch}-breenix/release/libc.a'
    manifest = import_module('userspace-manifest')
    if E6_LIBC_SYMBOL not in manifest.archive_symbols(libc.read_bytes()):
        raise ValueError(f'{libc} is not an E6 libc archive; run userspace/programs/build.sh --arch {arch}')
    library = Path(subprocess.check_output([ROOT / 'scripts/rust-fork.sh', 'e6-library'], text=True).strip())
    if out.exists() or out.is_symlink():
        raise ValueError(f'capture already exists: {out}')
    out.parent.mkdir(parents=True, exist_ok=True)
    builder = import_module('stage-e6-sysroot')
    with tempfile.TemporaryDirectory(prefix='.e6-toolchain-', dir=out.parent) as directory:
        work = Path(directory)
        staged = work / 'staged'
        builder.stage(arch, library.parent, staged, rustc=twin)
        result = work / 'capture'
        lib = result / 'sysroot' / tool_sysroot(arch)
        lib.mkdir(parents=True)
        for rlib in sorted((staged / 'sysroot' / tool_sysroot(arch)).glob('*.rlib')):
            shutil.copyfile(rlib, lib / rlib.name)
        tools = result / 'lib/tools'
        tools.mkdir(parents=True)
        shutil.copyfile(libc, tools / 'libc.a')
        shutil.copyfile(ROOT / 'userspace/programs/linker.ld', tools / 'linker.ld')
        generation = json.loads((staged / '.breenix-generation.json').read_text())
        (result / 'generation.json').write_text(json.dumps(
            {name: generation[name] for name in ('compiler', 'std_patch_sha256', 'targets')},
            indent=2, sort_keys=True) + '\n')
        for path in result.rglob('*'):
            path.chmod(0o755 if path.is_dir() else 0o444)
        result.rename(out)
    return out


def corpus_digest(twin, sysroot, arch):
    """The tool target hello.o the rustc suite expects (toolchain/rust-host/k5/README.md)."""
    # The invocation and environment of scripts/rust-host/rustc_port.py compile_corpus.
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory) / 'hello.o'
        subprocess.run([twin, '--edition=2021', '--sysroot', sysroot, '-Dwarnings', '--emit=obj',
                        '--target', ROOT / f'{arch}-breenix.json', '--crate-type=lib',
                        'hello.rs', '-o', output], cwd=RECORDS / 'k5/corpus', check=True,
                       timeout=60, env={'RUST_TARGET_PATH': str(ROOT)})
        return sha256(output)


def write_record(arch, out, twin, kd=None, bld=None):
    pins = tomllib.loads((ROOT / 'rust-fork.toml').read_text())
    generation = json.loads((out / 'generation.json').read_text())
    if generation['compiler']['sha256'] != sha256(twin):
        raise ValueError(f'{out} was not built by {twin}')
    if generation['std_patch_sha256'] != sha256(OVERLAY):
        raise ValueError(f'{out} predates the current E6 std overlay; capture again')
    files = {str(path.relative_to(out)): sha256(path) for path in sorted(out.rglob('*'))
             if path.is_file() and path.name != 'generation.json'}
    record = {
        'arch': arch,
        'compiler': generation['compiler'],
        'fork': {'commit': pins['commit'], 'hosted_commit': pins['hosted']['commit'],
                 'overlay_sha256': generation['std_patch_sha256']},
        'targets': {f'targets/{name}': sha256(ROOT / name) for name in target_files(arch)},
        'files_sha256': files,
        'hello_o_sha256': corpus_digest(twin, out / 'sysroot', arch),
    }
    if arch == 'x86_64':
        if kd is None or bld is None:
            raise ValueError('the x86-64 record pins the devbox bld and runtime: pass --kd and --bld')
        record['bld'] = sha256(bld / 'bld')
        record['runtime'] = {name: sha256(kd / name) for name in ('ld-breenix.so', 'libc.so')}
    path = record_path(arch)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(record, indent=2, sort_keys=True) + '\n')
    return path


def sysroot_pins(record, arch):
    """The tool target rlib pins in the shape of k5['sysroot']['files_sha256']."""
    return {name.removeprefix('sysroot/'): digest for name, digest in record['files_sha256'].items()
            if name.startswith(f'sysroot/{tool_sysroot(arch)}/')}


def tool_inputs(record):
    """The static link inputs in the shape of k6['inputs']."""
    return {name: {'sha256': digest} for name, digest in record['files_sha256'].items()
            if name.startswith('lib/tools/')}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest='command', required=True)
    for name in ('capture', 'record'):
        command = commands.add_parser(name)
        command.add_argument('--arch', choices=('x86_64', 'aarch64'), required=True)
        command.add_argument('--twin', type=Path, required=True, help='the K5 Mac twin rustc')
        command.add_argument('--out' if name == 'capture' else '--capture', type=Path, dest='out')
    commands.choices['record'].add_argument('--kd', type=Path, help='x86-64: directory with ld-breenix.so and libc.so')
    commands.choices['record'].add_argument('--bld', type=Path, help='x86-64: directory with the E6 bld')
    args = parser.parse_args()
    out = (args.out or default_capture(args.arch)).absolute()
    try:
        if args.command == 'capture':
            print(capture(args.arch, args.twin.absolute(), out))
        else:
            print(write_record(args.arch, out, args.twin.absolute(), args.kd, args.bld))
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'{parser.prog}: {error}\n')


if __name__ == '__main__':
    main()
