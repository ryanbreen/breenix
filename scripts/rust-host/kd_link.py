#!/usr/bin/env python3
"""Link the hosted Rust tools with ELF lld and a shared Breenix libc."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


# The programs of Rust's own tools: rustdoc, clippy-driver, and rustfmt use the driver, the others do not.
TOOL = re.compile(r'(cargo_fmt|cargo_clippy|clippy_driver|git_rustfmt|rustdoc|rustfmt|rustfmt_format_diff)'
                  r'(?:_tool_binary)?-[0-9a-f]+')


def prepare_bunwind(inputs, lld, *, archive=None, rlib=None):
    root = Path(__file__).resolve().parents[2]
    source = rlib or archive or (root / 'userspace/programs/target/hosted/bunwind'
                                 / 'x86_64-breenix-hosted/release/libbunwind.a')
    tools = Path(lld).parent.parent
    ar, nm, objcopy = (tools / name for name in ('llvm-ar', 'llvm-nm', 'llvm-objcopy'))
    members = subprocess.check_output([ar, 't', source], text=True).splitlines()
    bunwind, = (name for name in members if name.startswith('bunwind-'))
    objects = [bunwind]
    if rlib is None:
        core, = (name for name in members if name.startswith('core-'))
        objects.append(core)
    # Use the hosted compiler's builtins and panic runtime. Keep bunwind's
    # own stand-alone panic handler private to its object.
    with tempfile.TemporaryDirectory(dir=inputs) as scratch:
        subprocess.run([ar, 'x', source, *objects], cwd=scratch, check=True)
        symbols = subprocess.check_output(
            [nm, '--defined-only', '--format=posix', bunwind], cwd=scratch, text=True,
        )
        panic, = (line.split()[0] for line in symbols.splitlines()
                  if line.split()[0].endswith('rust_begin_unwind'))
        subprocess.run([objcopy, '--localize-symbol', panic, bunwind], cwd=scratch, check=True)
        subprocess.run([ar, 'crs', 'libbunwind.a', *objects], cwd=scratch, check=True)
        output = inputs / 'libbunwind.a'
        (Path(scratch) / output.name).replace(output)
    return output


def add_private_core(archive, core, lld):
    """Put core in bunwind's object, and leave only the names of the C interface global.

    Link-time optimization takes core into a program that has std of its own, without what only
    bunwind uses, and then the library beside it would define the rest twice."""
    nm, objcopy = (Path(lld).parent.parent / name for name in ('llvm-nm', 'llvm-objcopy'))
    whole = archive.with_name('bunwind-hosted.o')
    subprocess.run([lld, '-r', '--whole-archive', archive, '--no-whole-archive', core, '-o', whole], check=True)
    symbols = subprocess.check_output([nm, '--extern-only', '--defined-only', '--format=posix', archive], text=True)
    names = {line.split()[0] for line in symbols.splitlines() if ' T ' in line}
    subprocess.run([objcopy, *(f'--keep-global-symbol={name}' for name in sorted(names)
                               if not name.startswith(('_ZN', '_R'))), whole], check=True)
    return whole


def prepare_stage_two_bunwind(inputs, lld, *, own_core=False):
    # An old staticlib's core refers to the panic symbols of its own sysroot.
    # Use the current hosted compiler's core, as in the K7 Cargo link.
    root = Path(__file__).resolve().parents[2]
    source = root / 'libs/bunwind/src/lib.rs'
    target = Path(os.environ['RUST_TARGET_PATH']) / 'aarch64-breenix-hosted.json'
    env = {key: value for key, value in os.environ.items() if key != 'CARGO_MAKEFLAGS'}
    with tempfile.TemporaryDirectory(dir=inputs) as scratch:
        subprocess.run([
            os.environ['RUSTC_REAL'], '--sysroot', os.environ['RUSTC_SYSROOT'],
            '--target', target, '--edition=2021', '--crate-name', 'bunwind', '--crate-type=rlib',
            '-Copt-level=3', '-Ccodegen-units=1', '-Crelocation-model=pic', '-Cpanic=abort',
            '-Coverflow-checks=yes', '-Cextra-filename=-hosted', '-Dwarnings',
            '--check-cfg=cfg(target_os,values("breenix"))', '--check-cfg=cfg(test)',
            f'--remap-path-prefix={root}=/breenix',
            '--out-dir', scratch, source,
        ], check=True, env=env)
        rlib = Path(scratch) / 'libbunwind-hosted.rlib'
        if own_core:
            core, = Path(os.environ['RUSTC_SYSROOT']).glob(f'lib/rustlib/{target.stem}/lib/libcore-*.rlib')
            return shutil.copyfile(add_private_core(rlib, core, lld), inputs / 'bunwind-hosted.o')
        return prepare_bunwind(inputs, lld, rlib=rlib)


def arm_stage_two(arch):
    return (arch == 'aarch64' and os.environ.get('RUSTC_STAGE') == '1'
            and os.environ.get('BREENIX_RELEASE_MODE') != 'stage1')


def prepare_getrandom(link, inputs, *, arch='x86_64', required=True):
    # Ruling 105's custom getrandom provider needs the exact rlib rustc chose.
    def is_getrandom(path):
        if not path.name.startswith('libgetrandom-'):
            return False
        dep_info = path.with_name(path.stem[3:] + '.d')
        return dep_info.is_file() and '/getrandom-0.3.3/src/' in dep_info.read_text()

    stage_two = arm_stage_two(arch)
    provider = next((path for arg in link if is_getrandom(path := Path(arg))), None)
    if provider is None and stage_two:
        # ThinLTO has already absorbed getrandom's code when rustc invokes LLD.
        # Find the rlib with this build's exact Cargo flags, excluding old builds.
        output = Path(link[link.index('-o') + 1])
        flags = os.environ['CARGO_ENCODED_RUSTFLAGS'].split('\x1f')
        fingerprints = output.parent.parent / '.fingerprint'
        matches = []
        for candidate in output.parent.glob('libgetrandom-*.rlib'):
            record = fingerprints / candidate.stem[3:] / 'lib-getrandom.json'
            if (is_getrandom(candidate) and record.is_file()
                    and json.loads(record.read_text())['rustflags'] == flags):
                matches.append(candidate)
        if not matches and not required:
            return None
        if len(matches) != 1:
            raise ValueError(f'expected one getrandom 0.3.3 rlib for the hosted stage-2 flags, found {len(matches)}')
        provider, = matches
    if provider is None and not required:
        return None
    if provider is None:
        raise ValueError('the hosted link has no getrandom 0.3.3 rlib')
    rustc = os.environ['X2_RUSTC']
    target = Path(os.environ['RUST_TARGET_PATH'])
    output = inputs / 'getrandom.o'
    sysroot = ['--sysroot', os.environ['RUSTC_SYSROOT']] if arch == 'aarch64' else []
    dependencies = ['-L', f"all={os.environ['X2_SYSROOT_DEPS']}"]
    if stage_two:
        # Stage 2 has the hosted std in its bootstrap sysroot. Adding the
        # seed sysroot here would put two copies of core on the search path.
        rustc = os.environ['RUSTC_REAL']
        dependencies = []
    subprocess.run([
        rustc, '--edition=2021', '--crate-type=lib', '--emit=obj', '-Dwarnings',
        '-Copt-level=2', '-Crelocation-model=pic', '--target', target / f'{arch}-breenix-hosted.json',
        *sysroot, *dependencies, '-L', f'dependency={provider.parent}',
        '--extern', f'getrandom={provider}',
        Path(__file__).resolve().parents[2] / 'toolchain/rust-host/k5/getrandom.rs',
        '-o', output,
    ], check=True, env={key: value for key, value in os.environ.items() if key != 'CARGO_MAKEFLAGS'})
    return output


def prepare_blake3(link, runtime, inputs, lld):
    name = 'libblake3_sse2_sse41_avx2_assembly.a'
    source = runtime / 'dynamic-libs' / name
    if source.is_file():
        return source
    directories = [Path(value) for flag, value in zip(link, link[1:]) if flag == '-L']
    directories.extend(Path(flag[2:]) for flag in link if flag.startswith('-L') and flag != '-L')
    matches = {path for path in directories if (path / name).is_file()}
    if len(matches) != 1:
        raise ValueError(f'expected one BLAKE3 native build directory, found {len(matches)}')
    directory, = matches
    objects = []
    for instruction_set in ('sse2', 'sse41', 'avx2'):
        member, = directory.glob(f'*-blake3_{instruction_set}_x86-64_unix.o')
        objects.append(member)
    output = inputs / name
    subprocess.run([Path(lld).parent.parent / 'llvm-ar', '--format=gnu', 'rcs', output, *objects],
                   check=True)
    return output


def without_runpath(link):
    flags = iter(link)
    for flag in flags:
        if flag in ('-rpath', '--rpath'):
            next(flags)
        elif not flag.startswith(('-rpath=', '--rpath=')):
            yield flag


def require_bunwind_only(link, lld, label):
    ar = Path(lld).parent.parent / 'llvm-ar'
    for arg in link:
        name = Path(arg).name
        if re.fullmatch(r'libunwind-[0-9a-f]+\.rlib', name):
            # Rust's unwind crate carries the bunwind selection metadata.
            members = subprocess.check_output([ar, 't', arg], text=True).splitlines()
            if any(member != 'lib.rmeta' and
                   not re.fullmatch(r'unwind-.*\.rcgu\.o', member) for member in members):
                sys.exit(f'{label} unwind rlib contains a native library member')
        elif arg in ('-lunwind', '--library=unwind') or re.match(
                r'(?:(?:-l|--library=):)?libunwind(?:[.-]|$)', name):
            sys.exit(f'{label} requires bunwind')
    if any(option in ('-l', '--library') and name == 'unwind'
           for option, name in zip(link, link[1:])):
        sys.exit(f'{label} requires bunwind')


def main(args):
    fallback = os.environ['BREENIX_X2_FALLBACK_LINKER']
    arch = os.environ.get('BREENIX_X2_ARCH', 'x86_64')
    if args[:2] == ['-flavor', 'gnu']:
        args = args[2:]
    link = []
    for arg in args:
        link.extend(arg[4:].split(',') if arg.startswith('-Wl,') else [arg])
    fallback_args = link if arch == 'aarch64' else args
    if '-o' not in link:
        os.execv(fallback, [fallback, *fallback_args])
    output = Path(link[link.index('-o') + 1])
    shared = any(arg in ('-shared', '--shared') for arg in link)
    driver = shared and re.fullmatch(r'librustc_driver-[0-9a-f]+\.so', output.name)
    executable = not shared and any(
        re.fullmatch(r'librustc_driver-[0-9a-f]+\.so', Path(arg).name) for arg in link
    )
    cargo = not shared and re.fullmatch(r'cargo(?:-[0-9a-f]+)?', output.name)
    tool = not shared and TOOL.fullmatch(output.name)
    if not (driver or executable or cargo or tool):
        os.execv(fallback, [fallback, *fallback_args])

    inputs = Path(os.environ['BREENIX_KD_BUILD_DIR'])
    lld = os.environ['BREENIX_X2_LLD']
    maps = Path(os.environ['BREENIX_X2_STAGE']) / 'maps'
    maps.mkdir(parents=True, exist_ok=True)
    link = [arg for arg in link
            if arg not in ('-lc', '-lc++', '-lbunwind') and Path(arg).name != 'libc.a']
    link_set = os.environ.get('BREENIX_RUSTC_LINK_SET')
    if link_set not in (None, 'k5', 'x2'):
        raise ValueError(f'unknown hosted rustc link set: {link_set}')
    # Keep the historical X2 link separate from the GNU-hash relink in #3401.
    hash_style = 'sysv' if link_set == 'x2' or (link_set == 'k5' and arch == 'x86_64') else 'both'
    runpath = '$ORIGIN/../lib:/lib'
    if arch == 'aarch64' or (link_set == 'k5' and executable):
        link = list(without_runpath(link))
        runpath = '$ORIGIN/../lib'
    if arch == 'aarch64':
        if not cargo and not tool:
            require_bunwind_only(link, lld, 'ARM hosted rustc')
        link.extend(('--fatal-warnings', '-z', 'max-page-size=4096'))
    link.extend(('--no-dependent-libraries', f'--hash-style={hash_style}', '-z', 'now',
                 '-z', 'relro', '-rpath', runpath))

    if driver:
        runtime = Path(os.environ['BREENIX_X2_RUNTIME'])
        blake3 = (prepare_blake3(link, runtime, inputs, lld),) if arch == 'x86_64' else ()
        link.extend(('-T', Path(__file__).with_name('kd-bases.ld'),
                     inputs / 'hosted_dso_handle.o', prepare_getrandom(link, inputs, arch=arch),
                     *blake3))
        if arm_stage_two(arch):
            unwind = prepare_stage_two_bunwind(inputs, lld)
            link.append('--no-undefined')
            if link_set == 'k5':
                jobs = int(os.environ['CARGO_BUILD_JOBS'])
                link.extend((f'--threads={jobs}', f'--thinlto-jobs={jobs}'))
        else:
            bunwind = os.environ.get('BREENIX_X2_BUNWIND')
            bunwind = Path(bunwind) if arch == 'aarch64' or bunwind else None
            unwind = prepare_bunwind(inputs, lld, archive=bunwind)
        link.extend((runtime / 'cxx-pic/lib/libc++.a', runtime / 'cxx-pic/lib/libc++abi.a',
                     unwind))
        map_name = output.name
    elif cargo:
        require_bunwind_only(link, lld, 'hosted Cargo')
        cargo_runtime = inputs / 'cargo'
        cargo_runtime.mkdir(exist_ok=True)
        link.extend(('-T', Path(__file__).with_name('kd-bases.ld'),
                     inputs / 'breenix-crt.o', '--no-pie', '--fatal-warnings',
                     '--no-allow-shlib-undefined',
                     '--image-base=0x40000000', '--dynamic-linker=/lib/ld-breenix.so',
                     prepare_getrandom(link, cargo_runtime, arch=arch),
                     prepare_bunwind(cargo_runtime, lld,
                                     rlib=Path(os.environ['BREENIX_K7_BUNWIND']))))
        map_name = 'cargo'
    else:
        if tool:
            # A tool has crates of its own, which unwind and may take random numbers. Several tools
            # link at the same time.
            require_bunwind_only(link, lld, tool[1])
            private = inputs / tool[1]
            private.mkdir(exist_ok=True)
            link.extend(('-T', Path(__file__).with_name('kd-bases.ld'), '--fatal-warnings'))
            random = prepare_getrandom(link, private, arch=arch, required=False)
            if random:
                link.append(random)
            if arm_stage_two(arch):
                alone = not any(Path(arg).name.startswith('librustc_driver-') for arg in link)
                link.append(prepare_stage_two_bunwind(private, lld, own_core=alone))
            else:
                link.append(prepare_bunwind(private, lld, archive=Path(os.environ['BREENIX_X2_BUNWIND'])))
        if arch == 'aarch64':
            link.append('--no-pie')
        link.extend((inputs / 'breenix-crt.o', '--allow-shlib-undefined',
                     '--image-base=0x40000000',
                     '--dynamic-linker=/lib/ld-breenix.so'))
        map_name = tool[1] if tool else 'rustc'
    link.extend(('--push-state', '--no-as-needed', inputs / 'libc.so', '--pop-state',
                 f'-Map={maps / (map_name + ".map")}'))
    os.execv(lld, [lld, *map(str, link)])


if __name__ == '__main__':
    main(sys.argv[1:])
