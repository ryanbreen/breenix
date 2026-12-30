#!/usr/bin/env python3
"""Preserve Rust bootstrap flags while applying hosted Cargo inputs."""
import json
import os
from pathlib import Path
import sys


HOST = 'aarch64-breenix-hosted'
MAC = 'aarch64-apple-darwin'
# Rust's tools beside rustc. They have its crates and its Cargo inputs.
TOOLS = ('rustdoc', 'clippy', 'rustfmt')
PROFILE_FLAGS = {'control': [], 'instrumented': ['-Cprofile-generate'], 'pgo': ['-Cprofile-use']}


def rustflags(env):
    encoded = env.get('CARGO_ENCODED_RUSTFLAGS')
    flags = env.get('RUSTFLAGS', '').split() if encoded is None else encoded.split('\x1f')
    return [flag for flag in flags if flag]


def hosted_arguments(args, env, target, compiler, library, tools=()):
    flags = rustflags(env)
    if 'BREENIX_RELEASE_REMAP' in env:
        remap = env['BREENIX_RELEASE_REMAP'].split('\x1f')
        flags.extend(remap)
        # The hosted driver's metadata includes the native proc-macro hashes.
        args.extend(('-Zhost-config', '-Ztarget-applies-to-host', '--config',
                     'target-applies-to-host=false', '--config', f'host.rustflags={json.dumps(remap)}'))
    mode = env['BREENIX_RELEASE_MODE']
    if target == HOST:
        flags.append('-Crelocation-model=pic')
    seed = env.get('BREENIX_RELEASE_SEED_STD')
    if seed and args[:1] == ['build'] and Path(env.get('RUSTC_SYSROOT', '')).name == 'stage0-sysroot':
        flags.append(f'-Lall={seed}')
    if args[:1] == ['build'] and compiler in args:
        if mode != 'stage1' and env.get('RUSTC_STAGE') == '1':
            if not {'-Clto=thin', '-Zdylib-lto'} <= set(flags):
                raise ValueError('the hosted stage-2 compiler requires the bootstrap ThinLTO flags')
            profile_flags = [flag.split('=', 1)[0] for flag in flags if flag.startswith('-Cprofile-')]
            if profile_flags != PROFILE_FLAGS[mode]:
                raise ValueError(f'the bootstrap profile flags do not match the build mode: {profile_flags}')
        flags.append('--cfg=getrandom_backend="custom"')
        if mode != 'stage1':
            flags.append('-Cprefer-dynamic=no')
        args.extend(('-Zunstable-options', '--config', env['BREENIX_RELEASE_CARGO_PATCHES'],
                     '--lockfile-path', env['BREENIX_RELEASE_CARGO_LOCK']))
    elif args[:1] == ['build'] and any(tool in args for tool in tools):
        if 'BREENIX_RELEASE_SEED_TEST' in env:
            flags.append(f"-Lall={env['BREENIX_RELEASE_SEED_TEST']}")
        flags.append('--cfg=getrandom_backend="custom"')
        args.extend(('-Zunstable-options', '--config', env['BREENIX_RELEASE_CARGO_PATCHES'],
                     '--lockfile-path', env['BREENIX_RELEASE_CARGO_LOCK']))
    if mode != 'stage1' and library in args:
        flags.append('-Cembed-bitcode=yes')
    env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join(flags)


def main():
    args = sys.argv[1:]
    env = os.environ.copy()
    cargo = env['BREENIX_RELEASE_CARGO']
    target = Path(args[args.index('--target') + 1]).stem if '--target' in args else ''
    fork = Path(env['BREENIX_RELEASE_FORK'])
    library = str(fork / 'library/sysroot/Cargo.toml')
    hosted = env.get('BREENIX_RELEASE_HOST', HOST)
    if target == hosted:
        compiler = str(fork / 'compiler/rustc/Cargo.toml')
        tools = [str(fork / f'src/tools/{tool}/Cargo.toml') for tool in TOOLS]
        hosted_arguments(args, env, target, compiler, library, tools)
        if 'BREENIX_RELEASE_PROFILE_RT' in env:
            env['RUST_COMPILER_RT_FOR_PROFILER'] = env['BREENIX_RELEASE_PROFILE_RT']
    std_libc = {MAC: 'BREENIX_RELEASE_NATIVE_LIBC', hosted: 'BREENIX_RELEASE_HOSTED_LIBC'}
    if target in std_libc and args[:1] == ['build'] and library in args:
        libc = env.get(std_libc[target])
        if libc:
            args.extend(('--config', f'patch.crates-io.libc.path={json.dumps(libc)}'))
        if target == MAC and 'BREENIX_RELEASE_REMAP' in env:
            env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join((*rustflags(env), env['BREENIX_RELEASE_REMAP']))
    os.execve(cargo, [cargo, *args], env)


if __name__ == '__main__':
    main()
