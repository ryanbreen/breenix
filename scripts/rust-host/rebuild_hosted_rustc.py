#!/usr/bin/env python3
"""Rebuild one K5 or X2 hosted rustc link set in a fresh directory.

With --tools, rustdoc, clippy-driver, cargo-clippy, rustfmt, and cargo-fmt are built beside rustc and its
driver. They are of the compiler that made them, so a toolchain takes all of them from one build."""

import argparse
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import tomllib

from cxx_runtime import ARCHES, ROOT, digest
from developer_sysroot import TOOL_PROGRAMS
from kd_link import prepare_bunwind
from stage2_cargo import TOOLS


MAC = 'aarch64-apple-darwin'
RECORDS = ROOT / 'toolchain/rust-host'
PATCH_DIRECTORY = '.breenix-hosted-inputs'


def run(*argv, **options):
    subprocess.run(argv, check=True, **options)


def output(*argv):
    return subprocess.check_output(argv, text=True).strip()


def wrapper(path, argv):
    path.write_text(f'#!/bin/sh\nexec {shlex.join(map(str, argv))} "$@"\n')
    path.chmod(0o755)
    return path


def link_directory(path, directory):
    if not path.is_symlink():
        path.symlink_to(directory, target_is_directory=True)
    if path.resolve() != directory.resolve():
        raise ValueError(f'{path}: points outside the selected build inputs')
    return path


def registry_archive(cargo_home, registry, name, version):
    crate = f'{name}-{version}'
    archives = sorted((cargo_home / 'registry/cache').glob(f'*/{crate}.crate'))
    if len(archives) != 1:
        raise ValueError(f'expected one cached registry archive for {crate}, found {len(archives)}')
    package, = (item for item in registry if (item['name'], item['version']) == (name, version))
    if digest(archives[0]) != package['checksum']:
        raise ValueError(f'{crate}: registry archive differs from the Rust lockfile')
    return archives[0], package['checksum']


def patched_cargo(args, record):
    patch_dir = args.cargo_inputs
    patch_dir.mkdir(parents=True, exist_ok=True)
    bindings = args.fork.parent / 'libs/libc'
    # Cargo hashes external path dependencies by absolute path before rustc
    # remaps source locations. Keep the patches under the Rust workspace.
    local_bindings = link_directory(patch_dir / 'libc-bindings', bindings)
    packages = {'libc': {'path': str(local_bindings)}}
    libc_version = tomllib.loads((bindings / 'Cargo.toml').read_text())['package']['version']
    versions = {('libc', libc_version)}
    lock_text = (args.fork / 'Cargo.lock').read_text()
    registry = tomllib.loads(lock_text)['package']
    native_libc = None
    if args.mode != 'stage1':
        archive, _ = registry_archive(args.cargo_home, registry, 'libc', libc_version)
        native_libc = patch_dir / archive.stem
        if not native_libc.is_dir():
            run('tar', '-xf', archive, '-C', patch_dir)
    for source in sorted((RECORDS / 'k5/patches').glob('*-breenix.patch')):
        name, version = source.name.removesuffix('-breenix.patch').rsplit('-', 1)
        crate = f'{name}-{version}'
        if name == 'stacker' and not args.tools:
            continue  # The recorded link sets are from before it.
        archive, checksum = registry_archive(args.cargo_home, registry, name, version)
        stamp = patch_dir / f'{crate}.sha256'
        expected = f'{checksum} {digest(source)}\n'
        if not (patch_dir / crate).exists():
            run('tar', '-xf', archive, '-C', patch_dir)
            env = dict(os.environ, GIT_CEILING_DIRECTORIES=str(patch_dir))
            run('git', 'apply', '--no-index', '--unidiff-zero', source, cwd=patch_dir / crate, env=env)
            stamp.write_text(expected)
        if not stamp.is_file() or stamp.read_text() != expected:
            raise ValueError(f'{crate}: use a fresh hosted Cargo input directory')
        alias = 'getrandom_02' if name == 'getrandom' else name
        packages[alias] = {'package': name, 'path': str(patch_dir / crate)}
        versions.add((name, version))
    config = patch_dir / 'config.toml'
    config.write_text('[patch.crates-io]\n' + ''.join(
        f'{name} = {{ ' + ', '.join(f'{key} = {json.dumps(value)}' for key, value in item.items()) + ' }\n'
        for name, item in packages.items()))
    lock = patch_dir / 'Cargo.lock'
    sections = lock_text.split('\n[[package]]\n')
    for index, section in enumerate(sections[1:], 1):
        package = tomllib.loads(section)
        if (package['name'], package['version']) in versions:
            sections[index] = re.sub(r'^(?:source|checksum) = .*\n', '', section, flags=re.MULTILINE)
    lock.write_text('\n[[package]]\n'.join(sections))
    if not args.tools and digest(lock) != record['ruling_108']['lockfile']['local_sha256']:
        raise ValueError('the hosted Cargo lockfile differs from the X2 ruling 108 receipt')
    return config, lock, native_libc


def llvm_config(args):
    native, directory, source, triple, *flags = args
    if not triple:
        value = output(native, *flags)
        if flags == ['--cxxflags']:
            value += f' -I{source}/include'
        print(value)
        return
    paths = {'--includedir': f'{directory}/include', '--libdir': f'{directory}/lib',
             '--host-target': triple, '--ldflags': f'-L{directory}/lib',
             '--cxxflags': shlex.join((f'-I{directory}/include', f'-I{source}/include',
                                       '-std=c++17', '-fno-exceptions', '-fno-rtti'))}
    if len(flags) == 1 and flags[0] in paths:
        print(paths[flags[0]])
        return
    flags = [flag for flag in flags if flag != '--system-libs']
    if flags:
        value = output(native, *flags)
        native_libdir = output(native, '--libdir')
        print(value.replace(native_libdir, f'{directory}/lib'))


def cross_llvm_config(args):
    # Run llvm-config on the Mac using the configured cross LLVM component graph.
    # The Mac's own llvm-config only describes its AArch64 and X86 backends.
    bridge = args.out / 'llvm-bridge'
    (bridge / 'bin').mkdir(parents=True)
    (bridge / 'lib').symlink_to(args.hosted_llvm / 'lib')
    binary = bridge / 'bin/llvm-config'
    cxxflags = shlex.split(output(args.native_llvm_config, '--cxxflags'))
    libraries = shlex.split(output(args.native_llvm_config, '--link-static', '--ldflags',
                                   '--libs', 'support', 'targetparser', '--system-libs'))
    run('/usr/bin/clang++', *cxxflags, '-I', args.fork / 'src/llvm-project/llvm/include',
        '-I', args.hosted_llvm / 'tools/llvm-config', args.llvm_source / 'tools/llvm-config/llvm-config.cpp',
        '-o', binary, *libraries)
    record = json.loads((RECORDS / 'k4' / f'{args.arch}.json').read_text())
    if output(binary, '--targets-built').split() != record['targets'].split(';'):
        raise ValueError('the hosted LLVM backend list differs from the K4 build record')
    return binary


def fallback(args):
    lld, kd, arch, *link = args
    if link[:2] == ['-flavor', 'gnu']:
        link = link[2:]
    flags = []
    for arg in link:
        flags.extend(arg[4:].split(',') if arg.startswith('-Wl,') else [arg])
    if arch == 'aarch64':
        flags.extend(('-z', 'max-page-size=4096'))
    if '-shared' in flags or '--shared' in flags:
        flags = [flag for flag in flags if flag not in ('-lbunwind', '-lc')]
        flags.extend((Path(kd) / 'libbunwind.a', Path(kd) / 'libc.so'))
    else:
        flags.extend(('-static', '-T', ROOT / 'userspace/programs/linker-hosted.ld'))
    run(lld, *flags, '--no-dependent-libraries', '-L', kd)


def profile_runtime(fork, scratch):
    source = fork / 'src/llvm-project/compiler-rt'
    runtime = scratch / 'compiler-rt'
    shutil.copytree(source / 'lib/profile', runtime / 'lib/profile')
    (runtime / 'include').symlink_to(source / 'include')
    patch = RECORDS / 'k5/patches/compiler-rt-breenix-profile.patch'
    run('git', 'apply', '--no-index', '--unidiff-zero', patch, cwd=runtime,
        env=dict(os.environ, GIT_CEILING_DIRECTORIES=str(scratch)))
    return runtime


def source_roots(args):
    return (
        (ROOT, '/breenix'),
        (args.fork, '/breenix-rust'),
        (args.fork.parent / 'libs/libc', '/breenix/libs/libc'),
        (args.stage0 / 'lib/rustlib/src/rust', '/breenix-stage0'),
        (args.cargo_home, '/breenix-cargo'),
        (args.cargo_inputs, '/breenix-cargo-inputs'),
    )


def publish_link_set(args, stage_dir, files):
    receipt = (RECORDS / 'k5' / f'{args.arch}-rebuild.json' if args.link_set == 'k5'
               else RECORDS / f'x2-{args.arch}-rebuild.json')
    first, second = json.loads(receipt.read_text())['builds_sha256'].values()
    if files != first or files != second:
        raise ValueError(f'{args.out / "digests.json"} differs from {receipt}')

    cache = Path.home() / 'Library/Caches/breenix-e25/host-checks'
    cache.mkdir(parents=True, exist_ok=True)
    destination = cache / f'{args.link_set}-{args.arch}'
    if destination.exists():
        for name, sha256 in first.items():
            if digest(destination / name) != sha256:
                raise ValueError(f'{destination / name} differs from {receipt}')
        return
    with tempfile.TemporaryDirectory(dir=cache) as directory:
        candidate = Path(directory) / 'stage'
        shutil.copytree(stage_dir, candidate)
        for name, sha256 in first.items():
            if digest(candidate / name) != sha256:
                raise ValueError(f'{candidate / name} differs from {receipt}')
        candidate.rename(destination)


def seed_test(args, target, out):
    """Build crate test, which rustdoc links, for the seed libraries of a stage-1 build: they have none."""
    lock = tomllib.loads((args.fork / 'library/Cargo.lock').read_text())
    version = {package['name']: package['version'] for package in lock['package']}
    registry = args.cargo_home / 'registry/src'
    width, = registry.glob(f"*/unicode-width-{version['unicode-width']}/src/lib.rs")
    getopts, = registry.glob(f"*/getopts-{version['getopts']}/src/lib.rs")
    out.mkdir()
    for name, edition, source in (('unicode_width', '2021', width), ('getopts', '2021', getopts),
                                  ('test', '2024', args.fork / 'library/test/src/lib.rs')):
        run(args.stage0 / 'bin/rustc', '--crate-name', name, f'--edition={edition}', '--crate-type=lib', source,
            '--target', target, '--sysroot', out, f'-Lall={args.seed_std}', f'-L{out}', '--out-dir', out,
            '-Copt-level=3', '-Crelocation-model=pic', '-Zforce-unstable-if-unmarked', '--cap-lints=allow',
            '-Cmetadata=seed', *(('--extern', 'getopts', '--extern', 'libc') if name == 'test' else ()),
            *(f'--remap-path-prefix={path}={label}' for path, label in source_roots(args)),
            cwd=args.fork, env=dict(os.environ, RUSTC_BOOTSTRAP='1', RUST_TARGET_PATH=str(ROOT),
                                    CFG_RELEASE_CHANNEL='dev'))
    return out


def prepare(args, record):
    tools = args.stage0 / 'lib/rustlib' / MAC / 'bin'
    lld = tools / 'gcc-ld/ld.lld'
    target = ROOT / f'{args.arch}-breenix-hosted.json'
    ordinary = ROOT / f'{args.arch}-breenix.json'
    scratch = args.out
    scratch.mkdir(parents=True)
    kd = scratch / 'kd'
    kd.mkdir()
    for name in ('libc.so', 'breenix-crt.o', 'hosted_dso_handle.o'):
        shutil.copyfile(args.kd / name, kd / name)
    prepare_bunwind(kd, lld, archive=args.bunwind)
    runtime = scratch / 'runtime'
    runtime.mkdir()
    (runtime / 'cxx-pic').symlink_to(args.cxx_build)
    cxx_headers = args.cxx_build / 'include/c++/v1'
    config, lock, native_libc = patched_cargo(args, record)
    script = Path(__file__).resolve()
    llvm_bin = args.llvm_bin
    triple = f'{args.arch}-unknown-none'
    fallback_link = wrapper(scratch / 'fallback', (sys.executable, script, 'fallback', lld, kd, args.arch))
    native_config = wrapper(scratch / 'mac-llvm-config', (sys.executable, script, 'llvm-config',
                            args.native_llvm_config, '', args.fork / 'src/llvm-project/llvm', ''))
    cross_config = wrapper(scratch / 'llvm-config', (sys.executable, script, 'llvm-config',
                                                     cross_llvm_config(args), args.hosted_llvm,
                                                     args.llvm_source, triple))
    c_flags = ('--no-default-config', f'--target={triple}', '-nostdlibinc', '-isystem',
               ROOT / 'libs/libbreenix-libc/include', '-D_POSIX_C_SOURCE=200809L',
               '-D__breenix__=1', '-D_DEFAULT_SOURCE')
    cc = wrapper(scratch / 'cc', (llvm_bin / 'clang', *c_flags))
    cxx = wrapper(scratch / 'cxx', (llvm_bin / 'clang++', '-nostdinc++', '-isystem', cxx_headers, *c_flags))
    ar = wrapper(scratch / 'ar', (llvm_bin / 'llvm-ar', '--format=gnu'))
    rustc = args.stage0 / 'bin/rustc'
    cargo = args.stage0 / 'bin/cargo'
    bootstrap = {
        'build': {'cargo': script.with_name('stage2_cargo.py'), 'rustc': rustc, 'build': MAC,
                  'rustfmt': args.stage0 / 'bin/rustfmt',
                  'host': [MAC, str(target)], 'target': [str(ordinary), str(target)],
                  'build-dir': scratch / 'build', 'jobs': args.jobs, 'docs': False,
                  'submodules': False, 'locked-deps': True},
        'llvm': {'download-ci-llvm': False, 'link-shared': False, 'use-libcxx': True},
        'rust': {'omit-git-hash': False, 'download-rustc': False, 'deny-warnings': False,
                 'lld': False, 'llvm-tools': False},
        f'target.{MAC}': {'llvm-config': native_config,
                          'llvm-filecheck': llvm_bin / 'FileCheck', 'llvm-has-rust-patches': True},
        f'target.{json.dumps(str(target))}': {
            'llvm-config': cross_config, 'llvm-filecheck': llvm_bin / 'FileCheck',
            'llvm-has-rust-patches': True, 'llvm-libunwind': 'no', 'cc': cc, 'cxx': cxx,
            'ar': ar, 'ranlib': llvm_bin / 'llvm-ranlib', 'linker': script.with_name('kd_link.py')},
        f'target.{json.dumps(str(ordinary))}': {'cc': cc, 'linker': fallback_link},
    }
    if args.mode != 'stage1':
        bootstrap['rust'].update({'codegen-units': 1, 'codegen-units-std': 1, 'optimize': 3,
                                  'debug-assertions': False, 'lto': 'thin'})
    if args.mode == 'instrumented':
        bootstrap['build']['profiler'] = True
    config_file = scratch / 'bootstrap.toml'
    config_file.write_text('change-id = 142379\n' + ''.join(
        f'\n[{name}]\n' + ''.join(f'{key} = {json.dumps(str(value) if isinstance(value, Path) else value)}\n'
                                  for key, value in section.items())
        for name, section in bootstrap.items()))
    temp = scratch / 'tmp'
    temp.mkdir()
    env = dict(os.environ, CARGO_BUILD_JOBS=str(args.jobs), CARGO_NET_OFFLINE='true', TMPDIR=str(temp),
               CARGO_HOME=str(args.cargo_home), RUST_TARGET_PATH=str(ROOT),
               BREENIX_RELEASE_MODE=args.mode, BREENIX_RELEASE_HOST=target.stem,
               BREENIX_RELEASE_CARGO=str(cargo), BREENIX_RELEASE_FORK=str(args.fork),
               BREENIX_RELEASE_CARGO_PATCHES=str(config), BREENIX_RELEASE_CARGO_LOCK=str(lock),
               BREENIX_RELEASE_SEED_STD=str(args.seed_std),
               BREENIX_RELEASE_REMAP='\x1f'.join(f'--remap-path-prefix={path}={label}'
                                                for path, label in source_roots(args)),
               RUSTC_DEBUGINFO_MAP=f'{scratch}=/breenix-build',
               BREENIX_KD_BUILD_DIR=str(kd), BREENIX_X2_RUNTIME=str(runtime),
               BREENIX_X2_STAGE=str(scratch / 'stage'), BREENIX_X2_ARCH=args.arch,
               BREENIX_X2_LLD=str(lld), BREENIX_X2_FALLBACK_LINKER=str(fallback_link),
               BREENIX_X2_BUNWIND=str(args.bunwind), BREENIX_RUSTC_LINK_SET=args.link_set,
               X2_RUSTC=str(rustc), X2_SYSROOT_DEPS=str(args.seed_std))
    if args.mode == 'instrumented':
        env['BREENIX_RELEASE_PROFILE_RT'] = str(profile_runtime(args.fork, scratch))
    if args.tools and args.mode == 'stage1':
        env['BREENIX_RELEASE_SEED_TEST'] = str(seed_test(args, target, scratch / 'seed-test'))
    if native_libc:
        # Bootstrap builds std in the nested library workspace. Its libc
        # patch must be workspace-relative for both the hosted and Mac std.
        library_patches = link_directory(args.fork / 'library' / PATCH_DIRECTORY, args.cargo_inputs)
        env['BREENIX_RELEASE_HOSTED_LIBC'] = str(library_patches / 'libc-bindings')
        env['BREENIX_RELEASE_NATIVE_LIBC'] = str(library_patches / native_libc.name)
    return config_file, env, target.stem


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('link_set', choices=('k5', 'x2'))
    parser.add_argument('arch', choices=ARCHES)
    for name in ('out', 'fork', 'stage0', 'native-llvm-config', 'hosted-llvm', 'llvm-source',
                 'llvm-bin', 'cxx-build', 'cargo-home', 'cargo-inputs', 'seed-std', 'kd', 'bunwind'):
        parser.add_argument(f'--{name}', type=Path, required=True)
    parser.add_argument('--profile', type=Path)
    parser.add_argument('--configure-only', action='store_true')
    parser.add_argument('--tools', action='store_true', help='build rustdoc, clippy, and rustfmt too')
    parser.add_argument('--publish', action='store_true', help='publish a matching set to the host-check cache')
    parser.add_argument('--mode', choices=('stage1', 'instrumented', 'pgo'), default='stage1')
    parser.add_argument('--jobs', type=int, choices=range(1, 9), default=4)
    args = parser.parse_args()
    for name, value in vars(args).items():
        if isinstance(value, Path):
            setattr(args, name, value.resolve())
    if (args.mode == 'stage1') != (args.profile is None):
        parser.error('the ARM64 release modes require a profile path')
    if (args.link_set, args.arch) == ('k5', 'aarch64') and args.mode == 'stage1':
        parser.error('ARM64 K5 requires the stage-2 release recipe')
    if args.mode != 'stage1' and (args.link_set, args.arch) != ('k5', 'aarch64'):
        parser.error('the stage-2 release recipe is for ARM64 K5')
    if args.publish and (args.configure_only or args.mode == 'instrumented'):
        parser.error('--publish requires an acceptance build')
    if args.out.exists():
        parser.error('the output directory must be fresh')
    if args.cargo_inputs != args.fork / PATCH_DIRECTORY:
        parser.error(f'--cargo-inputs must be {PATCH_DIRECTORY} inside the private Rust checkout')
    # The hosted pin has since moved in std alone. A compiler of another commit would have another
    # version, and could not read the libraries that the K5 Mac twin makes.
    pin = json.loads((RECORDS / 'k5/aarch64.json').read_text())['fork_commit']
    if output('git', '-C', args.fork, 'rev-parse', 'HEAD') != pin:
        raise ValueError(f'the compiler checkout is not at {pin}, the commit of the K5 record')
    record = json.loads((RECORDS / 'x2.json').read_text())
    if args.link_set == 'k5':
        if args.arch == 'x86_64':
            selected = json.loads((RECORDS / 'k5/x86_64-rebuild.json').read_text())
            libc_sha256 = selected['builds_sha256']['one']['lib/libc.so']
        else:
            selected = json.loads((RECORDS / 'k5/aarch64.json').read_text())
            libc_sha256 = selected['hosted_link']['libc_sha256']
    else:
        selected = record if args.arch == 'x86_64' else json.loads((RECORDS / 'x2-aarch64.json').read_text())
        libc_sha256 = selected['artifacts']['libc']['sha256']
    if not args.tools and digest(args.kd / 'libc.so') != libc_sha256:
        raise ValueError('the shared libc differs from the selected K5 or X2 link record')
    tree = ('git', '-C', args.fork, 'status', '--porcelain', '--ignore-submodules=none',
            '--', 'compiler', 'src/llvm-project')
    if output(*tree):
        raise ValueError('the pinned compiler and LLVM source trees must be clean')
    config_file, env, target = prepare(args, record)
    if args.configure_only:
        return
    if args.tools:
        # Without this, rustdoc runs doc tests only for targets that are built into the compiler.
        patch = RECORDS / 'k5/patches/rustdoc-host-target.patch'
        apply = ('git', '-C', args.fork, 'apply')
        if subprocess.run((*apply, '--reverse', '--check', patch), capture_output=True).returncode:
            run(*apply, patch)
    stage = '1' if args.mode == 'stage1' else '2'
    tools = [f'src/tools/{tool}' for tool in TOOLS] if args.tools else []
    argv = [sys.executable, 'x.py', 'build', '--stage', stage, 'compiler/rustc', *tools, '--host',
            ROOT / f'{target}.json', '--config', config_file, '--verbose']
    if args.mode != 'stage1':
        option = 'generate' if args.mode == 'instrumented' else 'use'
        argv.extend((f'--rust-profile-{option}', args.profile))
    run(*argv, cwd=args.fork, env=env)
    if output(*tree):
        raise ValueError('the build changed the pinned compiler or LLVM source tree')
    hosted = args.out / 'build' / target / f'stage{stage}'
    stage_dir = args.out / 'stage'
    driver, = (hosted / 'lib').glob('librustc_driver-*.so')
    built = args.out / 'build' / MAC / f'stage{int(stage) - 1}-tools-bin'
    programs = [(hosted / 'bin/rustdoc' if name == 'rustdoc' else built / name, 'bin')
                for name in (TOOL_PROGRAMS if args.tools else ())]
    for path, directory in ((hosted / 'bin/rustc', 'bin'), *programs, (driver, 'lib'),
                            (args.kd / 'libc.so', 'lib')):
        (stage_dir / directory).mkdir(exist_ok=True)
        shutil.copy2(path, stage_dir / directory / path.name)
    for path in sorted((stage_dir / 'maps').glob('*.map')):
        pending = path.with_suffix('.normalized')
        temporary = re.compile(r'/breenix-build/tmp/rustc[\w]+/')
        link_roots = ((args.out, '/breenix-build'), (args.hosted_llvm, '/breenix-llvm'),
                      (args.cxx_build, '/breenix-cxx'), (args.seed_std, '/breenix-seed'))
        with path.open() as source, pending.open('w') as destination:
            for line in source:
                for root, label in link_roots:
                    line = line.replace(f'{root}/', f'{label}/')
                destination.write(temporary.sub('/breenix-build/tmp/rustc/', line))
        pending.replace(path)
    files = {str(path.relative_to(stage_dir)): digest(path)
             for path in sorted(stage_dir.glob('*/*')) if path.is_file()}
    (args.out / 'digests.json').write_text(json.dumps(files, indent=2) + '\n')
    if args.publish:
        publish_link_set(args, stage_dir, files)


if __name__ == '__main__':
    if sys.argv[1:2] == ['llvm-config']:
        llvm_config(sys.argv[2:])
    elif sys.argv[1:2] == ['fallback']:
        fallback(sys.argv[2:])
    else:
        main()
