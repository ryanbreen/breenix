#!/usr/bin/env python3
"""Stage the pinned Breenix development toolchain on the Mac."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from rust_host_stage import (ROOT, e6_toolchain, hosted_runtime_entries, require_compiler_identities,
                             require_e2fsprogs, sha256, stage_files, tool_target_entries, tool_target_link_inputs,
                             verify_hosted_elf)
import developer_sysroot
from developer_sysroot import TOOL_PROGRAMS
from userspace_generation import require_legacy

ARCHES = ('x86_64', 'aarch64')
TOOLCHAIN_ID = re.compile(r'(x86_64|aarch64)-[0-9a-f]{8}-[0-9a-f]{8}')
RECORDS = ROOT / 'toolchain/rust-host'


def read_json(path):
    return json.loads(path.read_text())


def manifest_bytes(record):
    return (json.dumps(record, indent=2, sort_keys=True) + '\n').encode()


def toolchain_arch(toolchain_id):
    match = TOOLCHAIN_ID.fullmatch(toolchain_id)
    if not match:
        raise ValueError('invalid toolchain id')
    return match[1]


def manifest_id(arch, record):
    commit = record['fork_commit']
    if not re.fullmatch(r'[0-9a-f]{40}', commit):
        raise ValueError('invalid K5 fork commit')
    digest = hashlib.sha256(manifest_bytes(record)).hexdigest()
    return f'{arch}-{commit[:8]}-{digest[:8]}'


def copy_pinned(root, name, source, mode, digest):
    relative = Path(name)
    if (relative.is_absolute() or '..' in relative.parts or str(relative) != name
            or not re.fullmatch(r'[a-zA-Z0-9_./-]+', name)):
        raise ValueError(f'invalid staging path: {name}')
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    with source.open('rb') as stream, path.open('xb') as output:
        shutil.copyfileobj(stream, output)
    if sha256(path) != digest:
        raise ValueError(f'{source}: SHA-256 differs from the E25 record for {name}')
    path.chmod(int(mode, 8))
    return {'size': path.stat().st_size, 'mode': mode, 'sha256': digest}


def runtime_path(out, toolchain_id):
    return out.parent / 'runtime' / toolchain_id


def verify_retained_runtime(directory, files):
    if (directory.is_symlink() or not directory.is_dir() or
            {path.name for path in directory.iterdir()} != {Path(name).name for name in files}):
        raise ValueError(f'staged runtime differs: {directory}')
    for name, facts in files.items():
        path = directory / Path(name).name
        if (path.is_symlink() or not path.is_file() or
                stat.S_IMODE(path.stat().st_mode) != int(facts['mode'], 8) or
                sha256(path) != facts['sha256']):
            raise ValueError(f'staged runtime differs: {path}')


def stage(arch, out, records, *, developer, sysroot, targets, fixture, cargo, bld, kd):
    require_legacy(out, records, developer, sysroot, targets, fixture, cargo, bld, kd)
    k5, k6, k7 = (read_json(records / name / f'{arch}.json')
                  for name in ('k5', 'k6', 'k7'))
    require_compiler_identities(k5, k6, k7, arch)
    # The tool target, its link inputs, bld and the runtime are the E6 capture
    # (scripts/rust-host/e6_toolchain.py, toolchain/rust-host/e6/<arch>.json).
    # Cargo keeps its K7 pin. The compiler, its driver, the tools of the same build, and the libraries for
    # programs written on Breenix are the developer capture (scripts/rust-host/developer_sysroot.py).
    e6 = read_json(records / 'e6' / f'{arch}.json')
    dev = read_json(records / 'developer' / f'{arch}.json')
    if dev['fork_commit'] != k5['fork_commit']:
        raise ValueError('the developer tools and the K5 compiler are of different commits')
    developer_sysroot.require_whole(arch, dev['files_sha256'])
    entries = [(name, developer / name, '0755' if name.startswith(('bin/', 'lib/librustc_driver-')) or
                name.endswith(('/bin/bld', '.so')) else '0444', digest)
               for name, digest in dev['files_sha256'].items()]
    entries.extend(tool_target_entries(sysroot, targets, e6, arch))
    entries.extend(tool_target_link_inputs(fixture, e6))
    entries.extend([
        ('bin/cargo', cargo, '0755', k7['cargo_sha256']),
        ('bin/bld', bld / 'bld', '0755', e6['bld']),
    ])

    runtime_pins = dict(e6['runtime'])
    runtime_entries, runtime_digests = hosted_runtime_entries(kd, runtime_pins, {})
    require_legacy(*(source for _, source, _, _ in entries))
    require_legacy(*(source for _, source, _ in runtime_entries))

    # Both trees stay private until every copied file matches its repository pin.
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='.devbox-stage-', dir=out.parent) as temporary:
        version, runtime = (Path(temporary) / name for name in ('toolchain', 'runtime'))
        files = {name: copy_pinned(version, name, source, mode, digest or
                                   k7['fixture_sha256'][name])
                 for name, source, mode, digest in entries}
        runtime_files = {name: copy_pinned(runtime, Path(name).name, source, mode,
                                           runtime_digests[name])
                         for name, source, mode in runtime_entries}
        verify_hosted_elf(runtime / 'libc.so', version / 'bin/rustc',
                          version / 'lib' / dev['driver'], version / 'bin/cargo', arch=arch,
                          interpreter=runtime / 'ld-breenix.so' if arch == 'aarch64' else None,
                          tools=[version / 'bin' / name for name in TOOL_PROGRAMS])
        manifest = {'fork_commit': k5['fork_commit'], 'files': files, 'runtime': runtime_files}
        toolchain_id = manifest_id(arch, manifest)
        manifest_path = version / 'MANIFEST.json'
        manifest_path.write_bytes(manifest_bytes({'id': toolchain_id, **manifest}))
        manifest_path.chmod(0o444)
        for tree in (version, runtime):
            for directory, _, _ in os.walk(tree):
                Path(directory).chmod(0o755)

        destination = out / toolchain_id
        runtime_destination = runtime_path(out, toolchain_id)
        if destination.exists() or destination.is_symlink():
            raise ValueError(f'staged toolchain already exists: {destination}')
        if runtime_destination.exists() or runtime_destination.is_symlink():
            verify_retained_runtime(runtime_destination, runtime_files)
        else:
            runtime_destination.parent.mkdir(parents=True, exist_ok=True)
            runtime.rename(runtime_destination)
        version.rename(destination)
    return toolchain_id


BCARGO = ROOT / 'userspace/commands/btest/bootstrap/bcargo'


def renew(version):
    """Make the x86-64 toolchain again with this commit's Rust library, and record it. Return the new version's ID.

    The compiler, Cargo, linker, and runtime stay those of `version`, beside which the new one is staged."""
    import dev_base as builder
    arch, version = 'x86_64', version.resolve()
    if toolchain_arch(verify_version(version)) != arch:
        raise ValueError(f'{version.name} is not an {arch} toolchain')
    out, runtime = version.parent, runtime_path(version.parent, version.name)
    twin, _ = builder.mac_twins()
    # One small program brings the C library and the library sources that the capture reads.
    env = {name: value for name, value in os.environ.items() if name not in ('BREENIX_E6_DEVBOX', 'BREENIX_DEV_BASE')}
    subprocess.run([ROOT / 'userspace/programs/build.sh', '--arch', arch, '-p', 'pgrep'], env=env, stdout=sys.stderr,
                   check=True)
    with tempfile.TemporaryDirectory(prefix='.devbox-renew-', dir=out.parent) as temporary:
        capture, developer, library = (Path(temporary) / name for name in ('capture', 'developer', 'library'))
        e6_toolchain.capture(arch, twin, capture)
        record = e6_toolchain.write_record(arch, capture, twin, runtime, version / 'bin')
        developer_sysroot.build(arch, twin, capture / 'lib/tools/libc.a', runtime / 'libc.so', library)
        developer_record = developer_sysroot.capture(arch, version, library, version / 'bin/bld', developer)
        toolchain_id = stage(arch, out, RECORDS, developer=developer, sysroot=capture / 'sysroot', targets=ROOT,
                             fixture=capture, cargo=version / 'bin/cargo', bld=version / 'bin', kd=runtime)
    text = BCARGO.read_text()
    for name, digest in (('manifest_sha', sha256(out / toolchain_id / 'MANIFEST.json')),
                         ('hello_sha', read_json(record)['hello_o_sha256'])):
        text, count = re.subn(rf'\b{name}=[0-9a-f]{{64}}\n', f'{name}={digest}\n', text)
        if count != 1:
            raise ValueError(f'{BCARGO} has no {name}')
    BCARGO.write_text(text)
    print(f'Commit {record.relative_to(ROOT)}, {developer_record.relative_to(ROOT)}, and {BCARGO.relative_to(ROOT)}, '
          f'and set BREENIX_E6_DEVBOX to {out / toolchain_id}', file=sys.stderr)
    return toolchain_id


def current_line(out, toolchain_id, installed_digests):
    arch = toolchain_arch(toolchain_id)
    path = out / toolchain_id / 'MANIFEST.json'
    require_legacy(path, runtime_path(out, toolchain_id))
    manifest = read_json(path)
    if manifest.pop('id') != toolchain_id or manifest_id(arch, manifest) != toolchain_id:
        raise ValueError(f'manifest does not match {toolchain_id}')
    runtime = manifest['runtime']
    verify_retained_runtime(runtime_path(out, toolchain_id), runtime)
    installed = {}
    for line in installed_digests:
        match = re.fullmatch(r'([0-9a-f]{64}) [ *](/lib/[a-z.-]+)', line.rstrip('\n'))
        if not match or match[2] not in runtime or match[2] in installed:
            raise ValueError('invalid installed runtime SHA-256 listing')
        installed[match[2]] = match[1]
    for name, facts in runtime.items():
        if installed.get(name) != facts['sha256']:
            raise ValueError(f'installed runtime SHA-256 for {name} differs from {toolchain_id}')
    return toolchain_id


SELECTION = '/usr/lib/breenix/rust-current'


def require_e6_version(toolchain_id, files, runtime):
    """Refuse a staged version whose tool target, bld or runtime is not this commit's E6 pins.

    A manifest that matches its own ID and runtime says nothing about which pins it was staged
    from, and an older version (a pre-E6 tool target) stays retained beside the current one.
    """
    arch = toolchain_arch(toolchain_id)
    e6 = read_json(RECORDS / 'e6' / f'{arch}.json')
    pins = {f'sysroot/{name}': digest for name, digest in e6_toolchain.sysroot_pins(e6, arch).items()}
    pins.update(e6['targets'])
    pins.update({f'lib/{Path(name).name}': facts['sha256']
                 for name, facts in e6_toolchain.tool_inputs(e6).items()})
    pins['bin/bld'] = e6['bld']
    # The libraries for programs written on Breenix come with the same C library and linker.
    hosted = f'lib/rustlib/{arch}-breenix-hosted'
    pins.update({f'{hosted}/bin/bld': e6['bld'], f'{hosted}/lib/libc.so': e6['runtime']['libc.so'],
                 f'{hosted}/lib/libc.a': pins['lib/libc.a']})
    rlibs = f'sysroot/{e6_toolchain.tool_sysroot(arch)}/'
    if ({name for name in files if name.startswith(rlibs)} != {name for name in pins if name.startswith(rlibs)}
            or any(files.get(name, {}).get('sha256') != digest for name, digest in pins.items())
            or {name: facts['sha256'] for name, facts in runtime.items()}
            != {f'/lib/{name}': digest for name, digest in e6['runtime'].items()}):
        raise ValueError(f"{toolchain_id} is not this commit's E6 toolchain "
                         f'(toolchain/rust-host/e6/{arch}.json); stage it again')


def verify_version(version):
    """Check a staged version's files against its own manifest; return its ID."""
    toolchain_id = version.name
    manifest = read_json(version / 'MANIFEST.json')
    if manifest.pop('id') != toolchain_id or manifest_id(toolchain_arch(toolchain_id), manifest) != toolchain_id:
        raise ValueError(f'manifest does not match {toolchain_id}')
    present = {str(path.relative_to(version)) for path in version.rglob('*') if not path.is_dir()}
    if present != {*manifest['files'], 'MANIFEST.json'}:
        raise ValueError(f'{version} does not hold the files its manifest lists')
    for name, facts in manifest['files'].items():
        if (version / name).is_symlink() or sha256(version / name) != facts['sha256']:
            raise ValueError(f'{version / name}: SHA-256 differs from the manifest')
    return toolchain_id


def e6_manifest(version):
    """Return a staged version's manifest if it matches its ID and is this commit's E6 pins."""
    toolchain_id = version.name
    manifest = read_json(version / 'MANIFEST.json')
    if manifest.pop('id') != toolchain_id or manifest_id(toolchain_arch(toolchain_id), manifest) != toolchain_id:
        raise ValueError(f'manifest does not match {toolchain_id}')
    require_e6_version(toolchain_id, manifest['files'], manifest['runtime'])
    return manifest


def release(version, image, target='x86_64', *, dev_base=False):
    """Write a staged version's selection and runtime into a paired root image.

    The paired deploy then publishes them with the root (docs/metal/paired-generations.md
    4.5); `paired verify` on the box checks the version is installed and its runtime matches.
    """
    version = Path(version).resolve()
    toolchain_id = version.name
    arch = toolchain_arch(toolchain_id)
    if arch != target:
        raise ValueError(f'{toolchain_id} cannot go into an {target} root')
    if dev_base and arch != 'x86_64':
        raise ValueError('the development commands are built for x86_64 roots only')
    manifest = e6_manifest(version)
    runtime = manifest['runtime']
    directory = runtime_path(version.parent, toolchain_id)
    verify_retained_runtime(directory, runtime)
    with tempfile.TemporaryDirectory() as scratch:
        selection = Path(scratch) / 'rust-current'
        selection.write_text(toolchain_id + '\n')
        # The /usr installer reserves rust-current for the selected root.
        replace_usr = dev_base and os.environ.get('BREENIX_REPLACE_USR') == '1'
        entries = [] if replace_usr else [(SELECTION, selection, '0644')]
        entries += [(name, directory / Path(name).name, facts['mode']) for name, facts in sorted(runtime.items())]
        directories = ['/lib', '/usr/lib', '/usr/lib/breenix']
        scripts = []
        recorded = {}
        groups = {}
        if dev_base:
            import dev_base as builder
            supplied = os.environ.get('BREENIX_DEV_BASE')
            directory = Path(supplied) if supplied else builder.build(version, manifest)
            stamp = builder.inputs()
            packages = {}
            for name, path, mode, gid in builder.programs():
                groups[path] = gid
                binary = builder.prebuilt(directory, name, stamp)
                recorded[path] = (directory / f'{name}.sha256').read_text().split()[1]
                entries.append((path, binary, mode))
                packages[name] = path
            receipt = Path(scratch) / 'userland.json'
            commit = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip()
            receipt.write_bytes(manifest_bytes({'commit': commit, 'packages': packages}))
            sources = {'usr/lib/breenix/userland.json': receipt,
                       'usr/bin/bcargo': ROOT / 'userspace/commands/btest/bootstrap/bcargo'}
            scripts.append('/usr/bin/bcargo')
            layout = ROOT / 'scripts/devbox/layout.tsv'
            for line in layout.read_text().splitlines():
                kind, path, mode, uid, gid = line.split()
                if kind == 'dir':
                    directories.append('/' + path)
                elif path in sources:
                    entries.append(('/' + path, sources[path], mode))
        stage_files(Path(image), directories, entries, shell_scripts=scripts, recorded=recorded,
                    groups=groups)
        for path, digest in recorded.items():
            print(f'{path} image SHA-256 matches Mac twin: {digest}', file=sys.stderr)
        if dev_base:
            subprocess.run([sys.executable, ROOT / 'scripts/check-layout.py', image, '--dev-base'],
                           check=True, stdout=sys.stderr)
    # metal-build records stdout as the selection published by this image.
    return '' if replace_usr else toolchain_id


def input_path(variable, default):
    return Path(os.environ.get(variable, default)).expanduser()


def default_inputs(arch):
    """Where scripts/rust-host and userspace/programs/build.sh leave each input."""
    programs = ROOT / 'userspace/programs/target'
    cache = Path.home() / 'Library/Caches/breenix-e25'
    fixture = input_path('BREENIX_E6_TOOLCHAIN', e6_toolchain.default_capture(arch))
    # The ARM64 outputs sit below the architecture where x86-64's predate it.
    cargo, kd = {'x86_64': ('bin/cargo', 'kd'), 'aarch64': ('aarch64/bin/cargo', 'kd/aarch64')}[arch]
    return {
        'fixture': fixture,
        'sysroot': input_path('BREENIX_K5_SYSROOT', fixture / 'sysroot'),
        'developer': input_path('BREENIX_DEVELOPER_TOOLS', cache / 'developer' / arch),
        'cargo': input_path('BREENIX_K7_STAGE', cache / 'k7/stage1') / cargo,
        'bld': programs / 'rust-link' / arch,
        'kd': input_path('BREENIX_KD_BUILD_DIR', programs / kd),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    staging = commands.add_parser('stage', help='verify and stage E25 artifacts')
    staging.add_argument('--arch', required=True, choices=ARCHES)
    staging.add_argument('--out', type=Path, required=True)
    staging.add_argument('--fixture', type=Path,
                         help='E6 tool target capture with lib/tools/{libc.a,linker.ld}')
    staging.add_argument('--sysroot', type=Path)
    staging.add_argument('--developer', type=Path, help='developer capture: rustc, its driver, the tools, and '
                                                        'the libraries for programs written on Breenix')
    staging.add_argument('--cargo', type=Path)
    staging.add_argument('--bld', type=Path, help='directory containing the pinned bld')
    staging.add_argument('--kd', type=Path, help='directory containing the pinned runtime')
    current = commands.add_parser('current', help='check installed SHA-256s from stdin and print CURRENT')
    current.add_argument('--out', type=Path, required=True)
    current.add_argument('id')
    publish = commands.add_parser('release', help="write a staged version's selection and runtime into a root")
    publish.add_argument('--version', type=Path, required=True, help='the staged <out>/<id> directory')
    publish.add_argument('--image', type=Path, required=True)
    publish.add_argument('--arch', choices=ARCHES, default='x86_64', help="the root's architecture")
    publish.add_argument('--dev-base', action='store_true', help='include the development commands')
    again = commands.add_parser('renew', help="make the x86-64 toolchain again with this commit's Rust library, "
                                              'record it, and print its ID')
    again.add_argument('--version', type=Path, default=os.environ.get('BREENIX_E6_DEVBOX'),
                       help='the version that it replaces; BREENIX_E6_DEVBOX by default')
    programs = commands.add_parser('programs', help='build the x86-64 development commands, or check those in '
                                                    'BREENIX_DEV_BASE, and print their directory')
    programs.add_argument('--version', type=Path, required=True, help='the staged <out>/<id> directory')
    programs.add_argument('names', nargs='*', help='the packages to build, or all')
    args = parser.parse_args()
    try:
        if args.command == 'stage':
            paths = default_inputs(args.arch)
            paths.update({name: value for name in paths if (value := getattr(args, name)) is not None})
            if args.fixture is not None and args.sysroot is None:
                paths['sysroot'] = input_path('BREENIX_K5_SYSROOT', args.fixture / 'sysroot')
            result = stage(args.arch, args.out, RECORDS, targets=ROOT, **paths)
        elif args.command == 'release':
            result = release(args.version, args.image, args.arch, dev_base=args.dev_base)
        elif args.command == 'renew':
            if args.version is None:
                raise ValueError('renew needs --version, or BREENIX_E6_DEVBOX')
            result = renew(args.version)
        elif args.command == 'programs':
            import dev_base as builder
            version = args.version.resolve()
            manifest = e6_manifest(version)
            if supplied := os.environ.get('BREENIX_DEV_BASE'):
                result = Path(supplied).resolve()
                stamp = builder.inputs()
                for name in args.names or [name for name, _, _, _ in builder.programs()]:
                    builder.prebuilt(result, name, stamp)
            else:
                result = builder.build(version, manifest, args.names)
        else:
            result = current_line(args.out, args.id, sys.stdin)
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        parser.exit(1, f'{parser.prog}: {error}\n')
    print(result)


if __name__ == '__main__':
    main()
