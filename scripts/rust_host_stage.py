#!/usr/bin/env python3
"""Install the hosted suite, probes and fixture on a private image."""

import argparse
from array import array
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent / 'metal'))
sys.path.insert(0, str(Path(__file__).resolve().parent / 'rust-host'))
import e6_toolchain
import hosted_libc_abi
from metal_root import require_e2fsprogs
from userspace_generation import require_legacy

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ROOT / 'userspace/programs'
SUITE_PATH = '/sbin/suite-rust-host'
PROBE_PATH = '/usr/libexec/breenix/rust-host/startup-probe'
UNWIND_PROBE_PATH = '/usr/libexec/breenix/rust-host/unwind-probe'
PROCESS_PROBE_PATH = '/usr/libexec/breenix/rust-host/process-probe'
MMAP_FIXTURE_PATH = '/usr/libexec/breenix/rust-host/mmap-fixture'
MMAP_FIXTURE_BYTES = 163_067_344  # Largest file mapping in the X0.9 profile.
# Leave room for the fixture and ext2 allocation metadata.
SCRATCH_HEADROOM = 192 * 1024 * 1024
HOSTED_HEADROOM = 64 * 1024 * 1024
HOSTED_TOOLCHAIN = '/usr/libexec/breenix/rustc'
CARGO_CORPUS = '/usr/libexec/breenix/cargo'
STAGING_PARENTS = ('/sbin', '/usr', '/usr/libexec', '/usr/libexec/breenix')


def sha256(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def probe_for_suite(selection, probe):
    return probe if 'rust-host' in selection.split(',') else None


def write_mmap_fixture(path):
    with path.open('wb') as output:
        chunk_bytes = 1024 * 1024
        for start in range(0, MMAP_FIXTURE_BYTES, chunk_bytes):
            end = min(start + chunk_bytes, MMAP_FIXTURE_BYTES)
            words = array('Q', range(start, end, 8))
            if sys.byteorder != 'little':
                words.byteswap()
            words.tofile(output)


def grow_ext2(image, blocks=None):
    """Resize the ext2 filesystem in `image` to its backing length, or to `blocks`.

    resize2fs refuses a filesystem whose last check is older than its last
    mount. create_ext2_disk.sh mounts a fresh image to fill it, so whenever the
    mount lands in a later second than mke2fs the image is in that state though
    clean. A forced preen check first records the check; it exits 1 when it
    corrected something, and anything higher is an error.
    """
    e2fsck, resize2fs = require_e2fsprogs('e2fsck', 'resize2fs')
    check = subprocess.run([e2fsck, '-f', '-p', image], capture_output=True)
    if check.returncode not in (0, 1):
        raise subprocess.CalledProcessError(check.returncode, check.args, check.stdout, check.stderr)
    command = [resize2fs, image] + ([str(blocks)] if blocks is not None else [])
    subprocess.run(command, check=True, capture_output=True)


def missing_directories(image, paths):
    """Return the directories in `paths` that `image` lacks, in order and without repeats.

    debugfs's mkdir of an existing name reports "already exists" but leaves its new
    directory inode and block written and unmarked in the bitmaps, so a later allocation
    in the same batch can take that block while the stray inode still names it. Staging
    therefore creates only the directories that are missing.
    """
    debugfs, = require_e2fsprogs('debugfs')
    missing = []
    for path in dict.fromkeys(paths):
        stat = subprocess.run([debugfs, '-R', f'stat {path}', image],
                              check=True, capture_output=True, text=True,
                              env={**os.environ, 'LC_ALL': 'C'})
        header = stat.stdout.splitlines()
        inode_type = re.match(r'^Inode:\s+\d+\s+Type:\s+(\S+)', header[0]) if header else None
        if inode_type:
            if inode_type[1] != 'directory':
                raise ValueError(f'{path} on {image} is not a directory')
        elif not stat.stdout and 'File not found by ext2_lookup' in stat.stderr:
            missing.append(path)
        else:
            raise ValueError(f'cannot inspect directory {path} on {image}: '
                             f'{header[0] if header else stat.stderr.strip()}')
    return missing


def stage(image, selection, suite, probe, process_probe, unwind_probe):
    probe = probe_for_suite(selection, probe)
    if probe is None:
        return
    entries = ((SUITE_PATH, suite), (PROBE_PATH, probe), (PROCESS_PROBE_PATH, process_probe), (UNWIND_PROBE_PATH, unwind_probe))
    for _, elf in entries:
        with elf.open('rb') as source:
            if source.read(4) != b'\x7fELF':
                raise ValueError(f'hosted Rust binary is not an ELF: {elf}')

    debugfs, = require_e2fsprogs('debugfs')
    with image.open('r+b') as disk:
        disk.truncate(image.stat().st_size + SCRATCH_HEADROOM)
    grow_ext2(image)
    with tempfile.TemporaryDirectory(prefix='rust-host-stage-') as temporary:
        directory = Path(temporary)
        fixture = directory / 'mmap-fixture'
        write_mmap_fixture(fixture)
        commands = directory / 'commands'
        directories = (*STAGING_PARENTS, '/usr/libexec/breenix/rust-host')
        commands.write_text(
            ''.join(f'mkdir {path}\n' for path in missing_directories(image, directories))
            + ''.join(f'rm {path}\nwrite "{elf.resolve()}" {path}\n'
                      f'set_inode_field {path} mode 0100755\n'
                      f'set_inode_field {path} uid 0\nset_inode_field {path} gid 0\n'
                      for path, elf in entries)
            + f'rm {MMAP_FIXTURE_PATH}\nwrite "{fixture.resolve()}" {MMAP_FIXTURE_PATH}\n'
            f'set_inode_field {MMAP_FIXTURE_PATH} mode 0100444\n'
            f'set_inode_field {MMAP_FIXTURE_PATH} uid 0\nset_inode_field {MMAP_FIXTURE_PATH} gid 0\n'
        )
        subprocess.run([debugfs, '-w', '-f', commands, image], check=True, capture_output=True)
        # debugfs may exit successfully after a command failed. Read the file back.
        with fixture.open('rb') as source, subprocess.Popen(
            [debugfs, '-R', f'cat {MMAP_FIXTURE_PATH}', image],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        ) as copied:
            expected = hashlib.file_digest(source, 'sha256').digest()
            actual = hashlib.file_digest(copied.stdout, 'sha256').digest()
            if copied.wait() != 0 or actual != expected:
                raise ValueError(f'hosted Rust staging readback differs for {MMAP_FIXTURE_PATH}')
        stat = subprocess.check_output(
            [debugfs, '-R', f'stat {MMAP_FIXTURE_PATH}', image], stderr=subprocess.DEVNULL,
        )
        if b'Mode:  0444' not in stat or not re.search(rb'User:\s+0\s+Group:\s+0', stat):
            raise ValueError(f'hosted Rust staging metadata differs for {MMAP_FIXTURE_PATH}')
    # debugfs may exit successfully after an individual command failed.
    for path, elf in entries:
        data = subprocess.check_output([debugfs, '-R', f'cat {path}', image], stderr=subprocess.DEVNULL)
        stat = subprocess.check_output([debugfs, '-R', f'stat {path}', image], stderr=subprocess.DEVNULL)
        if (data != elf.read_bytes() or b'Mode:  0755' not in stat
                or not re.search(rb'User:\s+0\s+Group:\s+0', stat)):
            raise ValueError(f'hosted Rust staging readback differs for {path}')


CXX_PROBES = ('static-init-order', 'guarded-static', 'containers-threads')


def stage_cxx_runtime(image, selection, suite, probes):
    if 'cxx-runtime' not in selection.split(','):
        return {}
    if len(probes) != len(CXX_PROBES):
        raise ValueError('expected all three C++ probes')
    prefix = '/usr/libexec/breenix/cxx-runtime'
    entries = [('/sbin/suite-cxx-runtime', suite, '0755')] + [
        (f'{prefix}/{name}', probe, '0755')
        for name, probe in zip(CXX_PROBES, probes)
    ]
    return stage_files(image, [prefix], entries)


def stage_llvm(image, selection, arch, suite, artifacts, corpus, linker):
    if 'llvm' not in selection.split(','):
        return {}
    prefix = '/usr/libexec/breenix/llvm'
    manifest = corpus / ('expect.json' if arch == 'x86_64' else 'expect-aarch64.json')
    inputs = sorted(corpus.glob('*.ll'))
    if not inputs or {path.name for path in inputs} != {
        entry['input'] for entry in json.loads(manifest.read_text())['objects']
    }:
        raise ValueError(f'LLVM corpus files differ from {manifest.name}')
    entries = [('/sbin/suite-llvm', suite, '0755')]
    entries.extend((f'{prefix}/bin/{name}', artifacts / name, '0755')
                   for name in ('llc', 'llvm-mc', 'bld'))
    entries.extend([(f'{prefix}/lib/libc.a', artifacts / 'libc.a', '0444'),
                    (f'{prefix}/linker.ld', linker, '0444')])
    entries.append((f'{prefix}/corpus/expect.json', manifest, '0444'))
    entries.extend((f'{prefix}/corpus/{path.name}', path, '0444') for path in inputs)
    return stage_files(image, [prefix, f'{prefix}/bin', f'{prefix}/lib', f'{prefix}/corpus'], entries)


def stage_dynamic(image, selection, artifacts):
    if 'dynamic' not in selection.split(','):
        return {}
    prefix = '/usr/libexec/breenix/dynamic'
    entries = [('/sbin/suite-dynamic', artifacts / 'suite-dynamic', '0755')]
    entries.extend((f'/lib/{name}', artifacts / name, '0755') for name in ('ld-breenix.so', 'libc.so'))
    entries.extend((f'{prefix}/{name}', artifacts / name, '0755')
                   for name in ('dynamic-probe', 'missing-interp', 'libkd-probe.so',
                                'dynamic-panic-probe', 'libkd-panic.so',
                                'dynamic-loader-probe', 'libkd-linked.so', 'libkd-opened.so'))
    return stage_files(image, ['/lib', prefix], entries)


def rustc_fixture_entries(artifacts, sysroot, targets, k5, e6, *, arch='x86_64'):
    driver = k5['hosted_link']['driver']
    yield 'bin/rustc', artifacts / 'rustc', '0755', k5['hosted_rustc_sha256']
    yield f'lib/{driver}', artifacts / driver, '0755', k5['hosted_driver_sha256']
    yield from tool_target_entries(sysroot, targets, e6, arch)


def tool_target_entries(sysroot, targets, e6, arch):
    # The tool target is the E6 capture built by the K5 Mac twin (records e6/<arch>.json).
    files = e6_toolchain.sysroot_pins(e6, arch)
    # The suites compile for the tool target. Resolving rustc's own hosted
    # target needs its JSON, so stage both specs with the tool target rlibs.
    tool_target = f'{arch}-breenix'
    relative = f'lib/rustlib/{tool_target}/lib'
    archives = sorted((sysroot / relative).glob('*.rlib'))
    if not archives or {str(p.relative_to(sysroot)) for p in archives} != set(files):
        raise ValueError('tool target sysroot differs from the E6 toolchain record')
    for source in archives:
        name = str(source.relative_to(sysroot))
        yield f'sysroot/{name}', source, '0444', files[name]
    for target in (tool_target, f'{tool_target}-hosted'):
        name = f'targets/{target}.json'
        yield name, targets / f'{target}.json', '0444', e6['targets'][name]


def verify_hosted_libc(kd, records, k5, rustc, cargo, *, arch='x86_64', abi_reference=None):
    libc = kd / 'libc.so'
    pin = json.loads((records / f'hosted-libc-{arch}.json').read_text())['sha256']
    if arch == 'aarch64':
        pin = pin['libc.so']
        if pin != k5['hosted_link']['libc_sha256']:
            raise ValueError('ARM hosted libc and K5 build records disagree')
        if sha256(abi_reference) != pin:
            raise ValueError(f'{abi_reference}: SHA-256 differs from the K5 libc ABI reference')
        libc_digest = sha256(libc)
        count = hosted_libc_abi.check(rust_tools(), abi_reference, libc)
        print(f'{libc}: retains {count} K5 exports and allocator has no getpid',
              file=sys.stderr, flush=True)
        if sha256(libc) != libc_digest:
            raise ValueError(f'{libc}: changed during validation')
        runtime = {'ld-breenix.so': sha256(kd / 'ld-breenix.so'), 'libc.so': libc_digest}
    else:
        runtime = json.loads((kd / 'build.json').read_text())
        if runtime['libc.so'] != pin or sha256(libc) != pin:
            raise ValueError(f'{libc}: SHA-256 differs from the hosted libc pin')
    verify_hosted_elf(libc, rustc / 'rustc', rustc / k5['hosted_link']['driver'], cargo,
                      arch=arch, interpreter=kd / 'ld-breenix.so' if arch == 'aarch64' else None)
    return runtime


def rust_tools():
    libdir = subprocess.check_output(['rustc', '--print', 'target-libdir'], cwd=ROOT,
                                     text=True, timeout=10).strip()
    return Path(libdir).parent / 'bin'


def verify_hosted_elf(libc, compiler, driver, cargo, *, arch='x86_64', interpreter=None, tools=()):
    readobj = rust_tools() / 'llvm-readobj'
    elf_format = {'x86_64': 'elf64-x86-64', 'aarch64': 'elf64-littleaarch64'}[arch]

    def symbols(path, needed, soname=None):
        elf, = json.loads(subprocess.check_output(
            [readobj, '--elf-output-style=JSON', '--dyn-symbols', '--needed-libs', path],
            timeout=15))
        summary = elf['FileSummary']
        if (summary['Format'] != elf_format or sorted(elf['NeededLibraries']) != sorted(needed)
                or (soname is not None and summary['LoadName'] != soname)):
            raise ValueError(f'{path.name}: unexpected hosted ELF dependencies')
        imports, exports = set(), set()
        # ELF gABI §5.1–5.4. The null symbol has no name. Definitions must
        # be global or weak and externally visible, as in ld-breenix lookup.
        for entry in elf['DynamicSymbols']:
            symbol = entry['Symbol']
            name = symbol['Name']['Name']
            if not name:
                continue
            if symbol['Section']['Value'] == 0:
                if arch == 'aarch64' and symbol['Binding']['Value'] == 2 and symbol['Value'] == 0:
                    continue
                imports.add(name)
            elif symbol['Binding']['Value'] in (1, 2) and (symbol['Other']['Value'] & 3) in (0, 3):
                exports.add(name)
        return imports, exports

    def verify(path, imports, exports):
        missing = sorted(imports - exports)
        if missing:
            raise ValueError(f'{path.name}: unresolved hosted imports: {", ".join(missing)}')

    libc_imports, libc_exports = symbols(libc, [], libc.name)
    verify(libc, libc_imports, set())
    driver_imports, driver_exports = symbols(driver, [libc.name], driver.name)
    verify(driver, driver_imports, libc_exports)
    compiler_imports, _ = symbols(compiler, [driver.name, libc.name])
    verify(compiler, compiler_imports, libc_exports | driver_exports)
    if cargo is not None:
        cargo_imports, _ = symbols(cargo, [libc.name])
        verify(cargo, cargo_imports, libc_exports)
    for tool in tools:
        # cargo-fmt has a std of its own. The others take that of the compiler.
        alone = tool.name == 'cargo-fmt'
        tool_imports, _ = symbols(tool, [libc.name] if alone else [driver.name, libc.name])
        verify(tool, tool_imports, libc_exports if alone else libc_exports | driver_exports)
    if interpreter is not None:
        interpreter_imports, _ = symbols(interpreter, [], interpreter.name)
        verify(interpreter, interpreter_imports, set())


def hosted_runtime_entries(kd, runtime, already_staged):
    entries, expected = [], {}
    for name in ('ld-breenix.so', 'libc.so'):
        path = f'/lib/{name}'
        if path in already_staged:
            if already_staged[path] != runtime[name]:
                raise ValueError(f'{path} differs from the hosted runtime build record')
        else:
            entries.append((path, kd / name, '0755'))
            expected[path] = runtime[name]
    return entries, expected


def ext2_stats(image, debugfs):
    output = subprocess.run([debugfs, '-R', 'stats', image], check=True,
                            capture_output=True, text=True,
                            env={**os.environ, 'LC_ALL': 'C'}).stdout
    return dict(line.split(':', 1) for line in output.splitlines() if ':' in line)


def stage_files(image, directories, entries, extra_headroom=0, *, align_to_block=False,
                recorded=None, scratch_headroom=None, shell_scripts=(), groups=None):
    groups = groups or {}
    require_legacy(image, *(source for _, source, _ in entries))
    expected = {}
    total_size = 0
    for path, source, mode in entries:
        with source.open('rb') as stream:
            if path in shell_scripts:
                if stream.readline() != b'#!/bin/sh\n':
                    raise ValueError(f'invalid shell launcher: {source}')
            elif int(mode, 8) & 0o111 and stream.read(4) != b'\x7fELF':
                raise ValueError(f'suite binary is not an ELF: {source}')
            stream.seek(0)
            expected[path] = hashlib.file_digest(stream, 'sha256').hexdigest()
        if recorded is not None and path in recorded and expected[path] != recorded[path]:
            raise ValueError(f'{path} differs from its build record')
        total_size += source.stat().st_size
    debugfs, = require_e2fsprogs('debugfs')
    growth = (total_size + scratch_headroom if scratch_headroom is not None
              else total_size * 2 + 16 * 1024 * 1024 + extra_headroom)
    target_size = image.stat().st_size + growth
    blocks = None
    if align_to_block or scratch_headroom is not None:
        block_size = int(ext2_stats(image, debugfs).get('Block size', '0'))
        if block_size <= 0:
            raise ValueError(f'cannot read ext2 block size for {image}')
        blocks = (target_size + block_size - 1) // block_size
        target_size = blocks * block_size
        # Automatic sizing can round down even when the backing length is aligned,
        # so the block count is given.
    with image.open('r+b') as disk:
        disk.truncate(target_size)
    grow_ext2(image, blocks)
    with tempfile.TemporaryDirectory(prefix='hosted-suite-stage-') as temporary:
        commands = Path(temporary) / 'commands'
        missing = missing_directories(image, (*STAGING_PARENTS, *directories))
        commands.write_text(
            ''.join(f'mkdir {path}\n' for path in missing)
            + ''.join(f'rm {path}\nwrite "{source.resolve()}" {path}\n'
                      f'set_inode_field {path} mode 010{mode}\n'
                      f'set_inode_field {path} uid 0\nset_inode_field {path} gid {groups.get(path, 0)}\n'
                      for path, source, mode in entries)
        )
        subprocess.run([debugfs, '-w', '-f', commands, image], check=True, capture_output=True)
    # debugfs can exit successfully even when one of its commands failed.
    for path, _, mode in entries:
        with subprocess.Popen([debugfs, '-R', f'cat {path}', image], stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL) as copied:
            actual = hashlib.file_digest(copied.stdout, 'sha256').hexdigest()
            if copied.wait() != 0 or actual != expected[path]:
                raise ValueError(f'staging readback differs for {path}')
        stat = subprocess.check_output([debugfs, '-R', f'stat {path}', image],
                                       stderr=subprocess.DEVNULL, text=True)
        # debugfs prints a leading octal zero even for a mode such as 02755.
        metadata = re.search(r'Type:\s+regular\s+Mode:\s+([0-7]+)\b', stat)
        if (not metadata or int(metadata[1], 8) != int(mode, 8)
                or not re.search(rf'User:\s+0\s+Group:\s+{groups.get(path, 0)}\b', stat)):
            raise ValueError(f'staging metadata differs for {path}')
    if scratch_headroom is not None:
        free = int(ext2_stats(image, debugfs)['Free blocks']) * block_size
        if free < scratch_headroom:
            # Growing small-block filesystems can consume part of the reserve
            # for allocation metadata. Leave room for the next resize as well.
            blocks += 2 * ((scratch_headroom - free) // block_size + 1)
            target_size = blocks * block_size
            with image.open('r+b') as disk:
                disk.truncate(target_size)
            grow_ext2(image, blocks)
            free = int(ext2_stats(image, debugfs)['Free blocks']) * block_size
        if image.stat().st_size != target_size or free < scratch_headroom:
            raise ValueError(f'{image}: unexpected backing size or insufficient scratch space '
                             f'({free} free bytes, need {scratch_headroom})')
    return expected


def rust_link_fixture_entries(artifacts, fixture, k6, *, tools_only=False, e6=None):
    build = json.loads((artifacts / 'build.json').read_text())['files_sha256']
    if not tools_only:
        yield '/sbin/suite-rust-link', artifacts / 'suite-rust-link', '0755', build['suite-rust-link']
    yield 'bin/bld', artifacts / 'bld', '0755', build['bld']
    if tools_only:
        # The hosted toolchain links the E6 tool target; fixture is its capture.
        yield from tool_target_link_inputs(fixture, e6)
    else:
        for name, record in k6['inputs'].items():
            yield name, fixture / name, '0444', record['sha256']


def tool_target_link_inputs(capture, e6):
    inputs = e6_toolchain.tool_inputs(e6)
    for name in ('linker.ld', 'libc.a'):
        relative = f'lib/tools/{name}'
        yield f'lib/{name}', capture / relative, '0444', inputs[relative]['sha256']


def stage_rust_link(image, arch, artifacts, fixture, records):
    prefix = '/usr/libexec/breenix/rust-link'
    k5 = json.loads((records / f'k5/{arch}.json').read_text())
    receipt = records / f'k6/{arch}.json'
    expectations = records / 'k6' / ('expect.json' if arch == 'x86_64' else f'expect-{arch}.json')
    k6 = json.loads(receipt.read_text())
    expect = json.loads(expectations.read_text())
    if (k6['rustc_sha256'], k6['rustc_commit']) != (k5['mac_rustc_sha256'], k5['fork_commit']):
        raise ValueError('K6 compiler identity differs from the K5 build record')

    entries = []
    expected = {}

    def add(path, source, mode, digest):
        if sha256(source) != digest or (path in expected and expected[path] != digest):
            raise ValueError(f'{path} differs from its build record')
        if path not in expected:
            entries.append((path, source, mode))
            expected[path] = digest

    # The K6 input inventory includes the exact libbunwind.a used for the
    # hosted replay. An independently rebuilt archive cannot replace it.
    for name, source, mode, digest in rust_link_fixture_entries(artifacts, fixture, k6):
        add(name if name.startswith('/') else f'{prefix}/{name}', source, mode, digest)
    for name, digest in k5['sysroot']['files_sha256'].items():
        source = f'sysroot/{name}'
        add(f'{prefix}/{source}', fixture / source, '0444', digest)

    directories = set()
    for name, link in k6['links'].items():
        relative = f'links/{name}/argv.json'
        source = fixture / relative
        argv_bytes = source.read_bytes()
        if json.loads(argv_bytes) != link['argv']:
            raise ValueError(f'{relative} differs from its build record')
        add(f'{prefix}/{relative}', source, '0444', hashlib.sha256(argv_bytes).hexdigest())
        reference = f'links/{name}/reference.elf'
        if name in expect and expect[name]['reference_sha256'] != link['reference_sha256']:
            raise ValueError(f'{reference} differs between the K6 record and expect.json')
        add(f'{prefix}/{reference}', fixture / reference, '0755', link['reference_sha256'])
        # Some recorded -L directories are empty. Keep the relative layout.
        directories.update(f'{prefix}/{arg}' for arg, option in zip(link['argv'][1:], link['argv'])
                           if option == '-L')
    control = expect['control']['archive']
    add(f'{prefix}/{control}', fixture / control, '0444', expect['control']['sha256'])
    metadata = expect['metadata']['archive']
    add(f'{prefix}/{metadata}', records / 'k6' / metadata, '0444', expect['metadata']['sha256'])
    for source in (receipt, expectations):
        add(f'{prefix}/{source.name}', source, '0444', sha256(source))
    for path in [*expected, *directories]:
        directories.update(str(parent) for parent in Path(path).parents
                           if str(parent).startswith(prefix))

    # Budget for the staged payload and a payload-sized replay workspace,
    # plus 16 MiB of headroom. Ext2 allocation also draws from this budget.
    staged = stage_files(image, sorted(directories), entries, align_to_block=True)
    if staged != expected:
        raise ValueError('Rust linker staging readback differs from the build records')
    return staged


def require_compiler_identities(k5, k6, k7, arch):
    cargo_build_compiler = k7['k5_compiler_digests']
    active_compiler = k7.get('staging_k5_compiler_digests', cargo_build_compiler)
    # Cargo's build receipt keeps the compiler that produced it. An ARM64
    # optimization build may replace the guest compiler at the same revision.
    if (active_compiler != {name: k5[name] for name in cargo_build_compiler}
            or any(k7[name] != k5[name] for name in ('fork_commit', 'compiler_tree', 'llvm_commit'))
            or cargo_build_compiler['mac_rustc_sha256'] != k5['mac_rustc_sha256']
            or (arch != 'aarch64' and active_compiler != cargo_build_compiler)
            or (k6['rustc_sha256'], k6['rustc_commit']) !=
            (k5['mac_rustc_sha256'], k5['fork_commit'])):
        raise ValueError('K7 and K6 compiler identities must match the K5 build record')


def stage_hosted_toolchain(image, suites, release, artifacts, rust_link, sysroot, capture, kd,
                           cargo, records, k5, kd_record, already_staged, *, arch='x86_64'):
    entries, expected = hosted_runtime_entries(kd, kd_record, already_staged)
    e6 = json.loads((records / f'e6/{arch}.json').read_text())
    files = list(rustc_fixture_entries(artifacts, sysroot, ROOT, k5, e6, arch=arch))
    self_host = 'self-host' in suites
    if cargo is not None:
        k6 = json.loads((records / f'k6/{arch}.json').read_text())
        k7 = json.loads((records / f'k7/{arch}.json').read_text())
        require_compiler_identities(k5, k6, k7, arch)
        if arch == 'aarch64' and k7['libc_sha256'] != k5['hosted_link']['libc_sha256']:
            raise ValueError('ARM K7 and K5 libc link records disagree')
        if self_host:
            files.extend(tool_target_link_inputs(capture, e6))
        else:
            files.extend(rust_link_fixture_entries(rust_link, capture, k6, tools_only=True, e6=e6))
        files.append(('bin/cargo', cargo, '0755', k7['cargo_sha256']))
        digests = k7['fixture_sha256']
        files = [(name, source, mode, digest or digests[name])
                 for name, source, mode, digest in files]
        if 'd1' in suites or self_host:
            replay_dir = 'selfhost' if self_host else 'd1'
            replay = json.loads((records / replay_dir / f'{arch}-mac.json').read_text())
            if self_host:
                # The Mac has its own executables and the hosted target rlibs.
                # Match the shared inputs used to produce the compared ELF files.
                tool_sysroot = f'sysroot/lib/rustlib/{arch}-breenix/'
                shared = {name: name for name, _, _, _ in files
                          if name.startswith((tool_sysroot, 'targets/'))}
                shared.update({f'lib/{name}': f'lib/tools/{name}' for name in ('linker.ld', 'libc.a')})
                replay['inputs'] = {f'fixture/{name}': replay['inputs'][mac_name]
                                    for name, mac_name in shared.items()}
            inputs = {f'fixture/{name}': (source, digest) for name, source, _, digest in files}
            for name, facts in replay['inputs'].items():
                source, digest = inputs[name]
                if digest != facts['sha256'] or source.stat().st_size != facts['size']:
                    raise ValueError(f'{name} differs from the {replay_dir} Mac twin input')
        if 'cargo' in suites:
            entries.extend((f'{CARGO_CORPUS}/{name}', records / 'k7' / name, '0444')
                           for name in digests if name.startswith('corpus/'))
            expected.update({f'{CARGO_CORPUS}/{name}': digest for name, digest in digests.items()
                             if name.startswith('corpus/')})

    if 'rustc' in suites:
        corpus = records / 'k5/corpus'
        expectations = 'expect-aarch64.json' if arch == 'aarch64' else 'expect.json'
        files.append(('corpus/expect.json', corpus / expectations, '0444', None))
        for name in ('hello.rs', 'type-error.rs', 'uses-std.rs'):
            files.append((f'corpus/{name}', corpus / name, '0444', None))
    for name, source, mode, digest in files:
        path = f'{HOSTED_TOOLCHAIN}/{name}'
        entries.append((path, source, mode))
        if digest is not None:
            expected[path] = digest
    runners = {
        'rustc': '/sbin/suite-rustc',
        'cargo': '/sbin/suite-cargo',
        'd1': '/sbin/suite-d1',
        'self-host': '/sbin/suite-self-host',
    }
    for name, path in runners.items():
        if name in suites:
            entries.append((path, release / Path(path).name, '0755'))

    base = Path('/usr/libexec/breenix')
    directories = {'/lib'}
    directories.update(str(parent) for path, _, _ in entries for parent in Path(path).parents
                       if base in parent.parents)
    return stage_files(image, sorted(directories), entries, recorded=expected,
                       scratch_headroom=HOSTED_HEADROOM)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--arch', choices=('x86_64', 'aarch64'), required=True)
    parser.add_argument('--suite', required=True)
    parser.add_argument('--image', type=Path, required=True)
    args = parser.parse_args()
    suites = args.suite.split(',')
    if args.arch == 'aarch64':
        if 'd1' in suites:
            parser.error('hosted d1 staging requires x86-64')
    release = PROGRAMS / f'target/hosted/{args.arch}-breenix-hosted/release'
    kd_default = PROGRAMS / 'target/kd'
    if args.arch == 'aarch64':
        kd_default /= 'aarch64'
    kd = Path(os.environ.get('BREENIX_KD_BUILD_DIR', kd_default))
    cache = Path(os.environ.get('BREENIX_RUSTC_PORT_BUILDS', ROOT / 'build/rustc-port'))
    records = ROOT / 'toolchain/rust-host'
    rustc = PROGRAMS / 'target/rustc' / args.arch
    rust_link = PROGRAMS / 'target/rust-link' / args.arch
    fixture_dir, fixture_env = (('fixture', 'BREENIX_K6_FIXTURE') if args.arch == 'x86_64'
                                else ('aarch64', 'BREENIX_K6_AARCH64_FIXTURE'))
    retained = Path.home() / 'Library/Caches/breenix-e25/k6' / fixture_dir
    fixture = Path(os.environ.get(fixture_env, retained)).expanduser()
    cargo_needed = bool({'cargo', 'd1', 'self-host'}.intersection(suites))
    hosted_toolchain = 'rustc' in suites or cargo_needed
    if hosted_toolchain:
        # The E6 tool target capture (scripts/rust-host/e6_toolchain.py) and its sysroot.
        capture = Path(os.environ.get('BREENIX_E6_TOOLCHAIN', e6_toolchain.default_capture(args.arch)))
        sysroot = Path(os.environ.get('BREENIX_K5_SYSROOT', capture / 'sysroot'))
        k7_stage = Path(os.environ.get('BREENIX_K7_STAGE', cache / 'k7/stage1'))
        if args.arch == 'aarch64':
            k7_stage /= 'aarch64'
        k5 = json.loads((records / f'k5/{args.arch}.json').read_text())
        cargo = k7_stage / 'bin/cargo' if cargo_needed else None
        require_legacy(args.image, release, kd, sysroot, capture, rustc, rust_link, fixture, cargo)
        abi_reference = Path(os.environ.get('BREENIX_KD_LIBC_INPUT')
                             or os.environ.get('BREENIX_HOSTED_LIBC')
                             or cache / 'shared-libc/libc.so').expanduser()
        kd_record = verify_hosted_libc(kd, records, k5, rustc, cargo,
                                      arch=args.arch, abi_reference=abi_reference)

    staged = stage_cxx_runtime(args.image, args.suite, release / 'suite-cxx-runtime',
                               [PROGRAMS / 'target/cxx-runtime' / args.arch / name for name in CXX_PROBES])
    staged.update(stage_llvm(args.image, args.suite, args.arch, release / 'suite-llvm',
                             PROGRAMS / 'target/llvm' / args.arch,
                             ROOT / 'toolchain/rust-host/k4/corpus', PROGRAMS / 'linker.ld'))
    staged.update(stage_dynamic(args.image, args.suite, kd))
    if 'rust-link' in suites:
        staged.update(stage_rust_link(args.image, args.arch, rust_link, fixture, records))
    if hosted_toolchain:
        staged.update(stage_hosted_toolchain(args.image, suites, release, rustc, rust_link,
                                              sysroot, capture, kd, cargo, records, k5, kd_record,
                                              staged, arch=args.arch))
    stage(args.image, args.suite, release / 'suite-rust-host',
          release / 'rust-host-startup-probe', release / 'rust-host-process-probe',
          release / 'rust-host-unwind-probe')
    if staged:
        print(json.dumps(staged, sort_keys=True))


if __name__ == '__main__':
    main()
