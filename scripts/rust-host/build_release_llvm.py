#!/usr/bin/env python3
"""Build the pinned K4 archives for a hosted release compiler."""
import argparse
import json
from pathlib import Path
import shlex
import subprocess
import time

from llvm_port import SUPPORT_PATCH, compile_targets
from cxx_runtime import ARCHES, ROOT, digest


def configure(args):
    cache = args.k4_source / '.breenix-patch-sha256'
    if cache.read_text().strip() != digest(SUPPORT_PATCH):
        raise ValueError('the build-local LLVM source must carry the pinned K4 Support patch')
    if not (args.cxx_headers / '__config_site').is_file():
        raise ValueError('the K3 C++ headers must be configured for Breenix')

    # LLVM uses the public Dl_info spelling. Breenix exposes the same layout
    # as Dl_info_t and already supplies the dladdr symbol in the shared libc.
    dladdr = args.out / 'breenix-dladdr.h'
    dladdr.write_text('#include <dlfcn.h>\nusing Dl_info = Dl_info_t;\n'
                      'extern "C" int dladdr(const void *, Dl_info *);\n')
    cflags = ['-nostdlibinc', '-isystem', str(ROOT / 'libs/libbreenix-libc/include'),
              '-D_POSIX_C_SOURCE=200809L']
    cxxflags = ['-nostdinc++', '-isystem', str(args.cxx_headers), *cflags,
                '-D__breenix__=1', '-D_DEFAULT_SOURCE', '-include', str(dladdr)]
    if args.mode != 'control':
        option = 'generate' if args.mode == 'instrumented' else 'use'
        cflags.append(f'-fprofile-{option}={args.profile}')
        cxxflags.append(f'-fprofile-{option}={args.profile}')

    settings = {
        'CMAKE_C_COMPILER': args.llvm_bin / 'clang',
        'CMAKE_CXX_COMPILER': args.llvm_bin / 'clang++',
        'CMAKE_ASM_COMPILER': args.llvm_bin / 'clang',
        'CMAKE_AR': args.llvm_bin / 'llvm-ar',
        'CMAKE_RANLIB': args.llvm_bin / 'llvm-ranlib',
        'CMAKE_C_FLAGS': shlex.join(cflags),
        'CMAKE_CXX_FLAGS': shlex.join(cxxflags),
        'LLVM_ENABLE_LIBCXX': 'ON',
        'LLVM_ENABLE_LTO': 'Thin',
        'LLVM_USE_LINKER': args.lld,
        'LLVM_TABLEGEN': args.llvm_bin / 'llvm-tblgen',
        'LLVM_NATIVE_TOOL_DIR': args.llvm_bin,
    }
    k4 = json.loads((ROOT / f'toolchain/rust-host/k4/{args.arch}.json').read_text())
    for arg in k4['configure']['command']:
        if arg.startswith('-D'):
            key, value = arg[2:].split('=', 1)
            settings.setdefault(key, value.replace('<repo>', str(ROOT)))
    return ['cmake', '-G', 'Ninja', '-S', args.k4_source / 'llvm', '-B', args.out,
            *(f'-D{key}={value}' for key, value in settings.items())]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('mode', choices=('control', 'instrumented', 'pgo'))
    parser.add_argument('--arch', choices=ARCHES, default='aarch64')
    for name in ('k4-source', 'cxx-headers', 'llvm-bin', 'lld', 'out'):
        parser.add_argument(f'--{name}', type=Path, required=True)
    parser.add_argument('--profile', type=Path)
    parser.add_argument('--jobs', type=int, default=4)
    parser.add_argument('--configure-only', action='store_true')
    args = parser.parse_args()
    if (args.mode == 'control') != (args.profile is None):
        parser.error('instrumented and PGO builds require --profile')
    if args.jobs < 1:
        parser.error('--jobs must be positive')
    for name, value in vars(args).items():
        if isinstance(value, Path):
            setattr(args, name, value.resolve())
    if args.mode == 'instrumented':
        args.profile.mkdir(parents=True, exist_ok=True)
    if args.mode == 'pgo' and not args.profile.is_file():
        parser.error('--profile must name the merged profile data')

    args.out.mkdir(parents=True, exist_ok=True)
    start = time.monotonic()
    subprocess.run(configure(args), check=True)
    if args.configure_only:
        return
    archives, _ = compile_targets(args.out)
    subprocess.run(['ninja', '-C', args.out, '-j', str(args.jobs), *archives], check=True)
    profile_digest = digest(args.profile) if args.mode == 'pgo' else None
    (args.out / 'release-build.json').write_text(json.dumps({
        'mode': args.mode, 'profile_sha256': profile_digest,
        'seconds': time.monotonic() - start,
    }, indent=2) + '\n')


if __name__ == '__main__':
    main()
