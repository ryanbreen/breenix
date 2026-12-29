#!/usr/bin/env python3
"""Content-keyed x86 userspace/disks, published only after byte-identical clean verification.

  gate-artifacts.py REPO LOGS            the x86 gate: a miss builds twice and publishes verified.json
  gate-artifacts.py --metal REPO LOGS    a metal boot: a miss builds once with leased incremental targets and
                                         publishes built-once.json under metal-artifacts/, which the x86
                                         gate never reads; the caller holds its metal-build lease
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import time
import importlib.util

spec = importlib.util.spec_from_file_location('gate_tree', Path(__file__).with_name('gate-tree.py'))
tree_cache = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tree_cache)


# U14's userspace console picture includes these production renderer sources.
CONSOLE_PICTURE_SOURCES = (
    'kernel/src/console/boxdraw.rs', 'kernel/src/console/grid.rs',
    'kernel/src/console/status.rs', 'kernel/src/console/raster.rs',
    'kernel/src/console/ribbon.rs', 'kernel/src/console/panel.rs',
)

# The license texts that scripts/licenses.py puts on a disk, wherever they are.
LICENSE_TEXTS = ('licenses', 'EXCEPTIONS.md', 'THIRD_PARTY_NOTICES', ':(glob)**/LICENSE*', ':(glob)**/COPYRIGHT*',
                 ':(glob)**/*NOTICE*')


def digest(path):
    result = hashlib.sha256()
    with path.open('rb') as handle:
        while data := handle.read(1024 * 1024):
            result.update(data)
    return result.hexdigest()


def tracked(repo, *paths):
    """The names of the files at `paths`, with Wonderland's and Gus Kit's for the links that lead to their worktrees."""
    def listed(folder, paths):
        return subprocess.check_output(['git', '-C', str(folder), 'ls-files', '-z', '--', *paths]).split(b'\0')
    links = [name for name in ('userland', 'libs/libvt') if (repo / name).is_symlink()]
    names = {name for name in listed(repo, paths) if name and os.fsdecode(name) not in [*links, 'guskit']}
    if links:
        # Cargo adds the libraries of Breenix's libbreenix to its lock file.
        names |= set(filter(None, listed(repo / 'build/wonderland', links))) - {b'userland/Cargo.lock'}
    if (repo / 'guskit').is_symlink():
        names |= {b'guskit/' + name for name in listed(repo / 'build/guskit', ['app', 'libs']) if name}
    return sorted(names)


def inputs(repo):
    """The names of the files of `repo` that the programs and the disks are made of."""
    names = tracked(repo,
        'userspace', 'userland', 'libs', 'toolchain/corpus/cases', 'fonts', 'xtask',
        'rust-fork.toml', 'bcrypt-pbkdf.toml', 'yescrypt-hash.toml', 'scripts/lanes.py', 'scripts/rust-fork.sh', 'scripts/gate-artifacts.py', 'scripts/create_ext2_disk.sh',
        'scripts/install-layout.sh', 'scripts/check-layout.py', 'scripts/ca-certificates.py', 'scripts/licenses.py', *LICENSE_TEXTS, 'scripts/userland_programs.py',
        '.cargo', 'Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', 'x86_64-breenix.json',
        'x86_64-breenix-c.json', 'x86_64-breenix-hosted.json', 'toolchain/targets/e6', 'scripts/breenix-cc', 'scripts/libc-symbol-audit.py',
        'scripts/libc-clean-archive.py', *CONSOLE_PICTURE_SOURCES)
    # Wonderland's and Gus Kit's own texts are beside the folders that the links lead to.
    texts = [f'build/{name}/{text}' for name in ('guskit', 'wonderland') for text in ('LICENSE-APACHE', 'LICENSE-MIT', 'NOTICE')]
    return names + [os.fsencode(name) for name in texts if (repo / name).is_file()]


def key(repo):
    result = hashlib.sha256(b'breenix-x86-userspace-v1\0')
    for name in inputs(repo):
        path = repo / os.fsdecode(name)
        result.update(name + b'\0' + path.read_bytes() + b'\0')
    # The external fork is an input, not merely a symlink/commit assertion.
    library = Path(os.environ.get('BREENIX_RUST_FORK_LIBRARY', str(repo / 'rust-fork/library')))
    for path in sorted(library.rglob('*')):
        if path.is_file() and 'target' not in path.relative_to(library).parts:
            result.update(str(path.relative_to(library)).encode() + b'\0' + path.read_bytes() + b'\0')
    for name in ('Cargo.toml', 'Cargo.lock', '.cargo/config.toml'):
        path = library.parent / name
        if path.exists():
            result.update(name.encode() + b'\0' + path.read_bytes())
    for command in (['rustc', '-Vv'], ['cargo', '-V'], ['mke2fs', '-V'], ['debugfs', '-V']):
        result.update(subprocess.check_output(command, cwd=repo, stderr=subprocess.STDOUT))
    # C programs are compiled by the clang scripts/breenix-cc selects.
    tool_dir = subprocess.check_output([str(repo / 'scripts/breenix-cc'), '--arch', 'x86_64', '--tool-dir'],
                                       cwd=repo, text=True).strip()
    result.update(subprocess.check_output([str(Path(tool_dir) / 'clang'), '--version'], cwd=repo))
    # Resolve every workspace's override, not only the root toolchain.
    sysroots = set()
    for workspace in (repo, repo / 'userspace/programs', repo / 'libs/libbreenix-libc'):
        if not workspace.exists():
            continue
        rustc = Path(subprocess.check_output(['rustup', 'which', 'rustc'], cwd=workspace, text=True).strip())
        sysroot = Path(subprocess.check_output(['rustc', '--print', 'sysroot'], cwd=workspace, text=True).strip())
        result.update(digest(rustc).encode())
        if sysroot in sysroots:
            continue
        sysroots.add(sysroot)
        for path in sorted((sysroot / 'bin').rglob('*')) + sorted((sysroot / 'lib').rglob('*')):
            if path.is_file():
                result.update(str(path.relative_to(sysroot)).encode() + b'\0' + digest(path).encode())
    variables = {'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'BREENIX_TRACE_DIAG_EARLY',
                 'BREENIX_WAIT_STRESS', 'RUSTUP_TOOLCHAIN',
                 'BREENIX_RUST_FORK_LIBRARY', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'MKE2FS_CONFIG', 'BREENIX_EXT2_BLOCK_SIZE'}
    variables.update(name for name in os.environ if name.startswith(('CARGO_PROFILE_', 'CARGO_TARGET_')))
    for variable in sorted(variables):
        result.update(variable.encode() + b'=' + os.environ.get(variable, '').encode() + b'\0')
    for config in {Path('/etc/mke2fs.conf'), Path(os.environ.get('MKE2FS_CONFIG', '/etc/mke2fs.conf'))}:
        if config.exists():
            result.update(str(config).encode() + b'\0' + config.read_bytes())
    for lockfile in ('Cargo.lock', 'userspace/programs/Cargo.lock'):
        result.update(lockfile.encode() + b'\0' + (repo / lockfile).read_bytes())
    for name in ('config', 'config.toml'):
        config = Path(os.environ['CARGO_HOME']) / name
        if config.exists():
            result.update(name.encode() + b'\0' + config.read_bytes())
    return result.hexdigest()


def canonical_ext2(path):
    """Normalize host clocks/UUID/hash seed/generations, never file bytes or topology.

    Gate images are clean ext2 filesystems. Their unmounted host bookkeeping is
    irrelevant to the guest but otherwise prevents byte-for-byte verification.
    Normalize every inode (including reserved ones) and backup superblock.
    """
    with path.open('r+b') as disk:
        disk.seek(1024)
        superblock = disk.read(1024)
        u16 = lambda offset: struct.unpack_from('<H', superblock, offset)[0]
        u32 = lambda offset: struct.unpack_from('<I', superblock, offset)[0]
        if u16(56) != 0xef53 or u32(96) & ~2 or u32(92) & 0x200:
            raise ValueError('canonicalization requires an ext2 filesystem with no unsupported incompat features')
        block = 1024 << u32(24)
        first, blocks, per_group, per_inode = u32(20), u32(4), u32(32), u32(40)
        groups = (blocks - first + per_group - 1) // per_group
        inode_size = u16(88) if u32(76) else 128
        disk.seek((first + 1) * block)
        descriptors = disk.read(groups * 32)
        def has_super(group):
            if not u32(100) & 1 or group in (0, 1):
                return True
            for base in (3, 5, 7):
                power = base
                while power < group:
                    power *= base
                if power == group:
                    return True
            return False

        for group in range(groups):
            table = struct.unpack_from('<I', descriptors, group * 32 + 8)[0]
            disk.seek(table * block)
            inodes = bytearray(disk.read(per_inode * inode_size))
            for index in range(per_inode):
                offset = index * inode_size
                # atime, ctime, mtime; dtime remains zero for a fresh image.
                struct.pack_into('<III', inodes, offset + 8, 946684800, 946684800, 946684800)
                struct.pack_into('<I', inodes, offset + 100, 0)  # generation
                if inode_size >= 160:
                    inodes[offset + 132:offset + 152] = bytes(20)  # extra time fields/crtime
            disk.seek(table * block)
            disk.write(inodes)
            if not has_super(group):
                continue
            position = 1024 if group == 0 else (first + group * per_group) * block
            disk.seek(position)
            backup = bytearray(disk.read(1024))
            if len(backup) == 1024 and struct.unpack_from('<H', backup, 56)[0] == 0xef53:
                for offset in (44, 48, 64, 264):  # mtime, wtime, lastcheck, mkfs_time
                    struct.pack_into('<I', backup, offset, 946684800)
                backup[104:120] = bytes.fromhex('7fabead6ba124c3b835be076230994d9')
                backup[236:252] = bytes(16)  # directory hash seed
                backup[136:200] = bytes(64)  # last mount path, host-specific
                disk.seek(position)
                disk.write(backup)


def checked(command, repo, log, *, userspace_prebuilt=False):
    environment = dict(os.environ, CARGO_BUILD_JOBS=os.environ.get('CARGO_BUILD_JOBS', '4'))
    if userspace_prebuilt:
        environment['BREENIX_USERSPACE_PREBUILT'] = '1'
    if 'BREENIX_GATE_CACHE_DIR' in os.environ:
        environment.update(BREENIX_USERSPACE_REMAP='1', BREENIX_REPRODUCIBLE_EXT2='1')
    with log.open('w') as output:
        status = subprocess.call(command, cwd=repo, env=environment, stdout=output, stderr=subprocess.STDOUT)
    if status:
        raise RuntimeError(f'{command[0]} failed ({status}); see {log}')
    # Match compile notices at the start of a line, even indented by build.sh.
    warnings = [line for line in log.read_text(errors='replace').splitlines()
                if line.lstrip().startswith(('warning:', 'warning[', 'error:', 'error['))]
    if warnings:
        raise RuntimeError(f'build warnings/errors: {warnings[:5]}; see {log}')


def build(repo, logs, label, targets=None):
    with tree_cache.timing('userspace-build', f'build={label}'):
        # Cargo hashes compiler arguments before rustc remaps source paths.
        # Stable paths must therefore include -L/linker flags and CARGO_HOME,
        # not just the strings ultimately embedded in the ELF. Mounts are
        # private to this foreground build; targets still belong to its lane
        # and Cargo's mutation locks still belong to its private Cargo home.
        command = ['unshare', '--mount', '--propagation', 'private', '--',
                 'bash', '-euc', '''
mkdir -p /run/breenix-gate/source /run/breenix-gate/cargo
mount --bind "$1" /run/breenix-gate/source
mount --bind "$2" /run/breenix-gate/cargo
export CARGO_HOME=/run/breenix-gate/cargo
if [ -n "$3" ]; then
    mkdir -p /run/breenix-gate/source/userspace/programs/target /run/breenix-gate/source/libs/libbreenix-libc/target
    mount --bind "$3/programs" /run/breenix-gate/source/userspace/programs/target
    mount --bind "$3/libc" /run/breenix-gate/source/libs/libbreenix-libc/target
fi
/run/breenix-gate/source/userspace/programs/build.sh
''', 'gate-userspace', str(repo), os.environ['CARGO_HOME'], str(targets) if targets else '']
        if sys.platform != 'linux' or 'BREENIX_GATE_CACHE_DIR' not in os.environ:
            command = [str(repo / 'userspace/programs/build.sh')]
        checked(command, repo, logs / f'{label}-userspace.log')
    with tree_cache.timing('disk-repack', f'build={label}'):
        # The preceding standalone build installed these ELFs; pack them unchanged.
        checked(['cargo', 'run', '-p', 'xtask', '--', 'create-test-disk'], repo,
                logs / f'{label}-test-disk.log', userspace_prebuilt=True)
        # Root contents, including inline boot scripts and layout helpers, belong
        # to the payload commit, just like the userspace binaries they install.
        checked([str(repo / 'scripts/create_ext2_disk.sh')], repo, logs / f'{label}-ext2.log')
        if 'BREENIX_GATE_CACHE_DIR' in os.environ:
            canonical_ext2(repo / 'testdata/ext2.img')
        shutil.copyfile(repo / 'testdata/ext2.img', repo / 'target/ext2.img')


def artifacts(repo):
    return sorted((repo / 'userspace/programs').glob('*.elf')) + [repo / 'target/test_binaries.img', repo / 'testdata/ext2.img']


def inventory(directory):
    return {str(p.relative_to(directory)): digest(p) for p in artifacts(directory)}


def install(entry, repo, manifest):
    # Remove leftovers first; deletions in build.sh must retire stale binaries.
    for path in (repo / 'userspace/programs').glob('*.elf'):
        if str(path.relative_to(repo)) not in manifest:
            path.unlink()
    for name in manifest:
        target = repo / name
        target.parent.mkdir(parents=True, exist_ok=True)
        if not target.is_file() or digest(target) != manifest[name]:
            shutil.copyfile(entry / name, target)
    shutil.copyfile(repo / 'testdata/ext2.img', repo / 'target/ext2.img')


def build_slot(acquire):
    helper = os.environ.get('HOST_SLOTS_HELPER')
    if helper and os.environ.get('BREENIX_SLOT_SESSION'):
        subprocess.run(['python3', helper, 'acquire' if acquire else 'release', 'x86-build'], check=True)


def cached_manifest(entry, name, cache_key):
    manifest = json.loads((entry / name).read_text())
    if not isinstance(manifest, dict) or not {'target/test_binaries.img', 'testdata/ext2.img'} <= manifest.keys() or not any(name.startswith('userspace/programs/') and name.endswith('.elf') for name in manifest):
        raise RuntimeError('invalid verified artifact inventory')
    if any(Path(name).is_absolute() or '..' in Path(name).parts for name in manifest):
        raise RuntimeError('invalid verified artifact path')
    if any(not (entry / name).is_file() or digest(entry / name) != checksum for name, checksum in manifest.items()):
        raise RuntimeError(f'corrupt artifact cache {cache_key}; refusing cached inputs')
    return manifest


def resolve_key(repo, logs):
    # The root workspace ignores its lockfile. Resolve as a clean checkout would,
    # then include exact package versions/checksums in the key.
    with tree_cache.timing('dependency-resolution'):
        checked(['cargo', 'generate-lockfile', '--manifest-path', str(repo / 'Cargo.toml')],
                repo, logs / 'resolve.log')
    with tree_cache.timing('userspace-input-key'):
        return key(repo)


def metal_cache_key(input_key):
    # Metal executes this deployed helper, which may differ from the checkout.
    return hashlib.sha256((input_key + '\0' + digest(Path(__file__))).encode()).hexdigest()


def metal_toolchain_key(repo):
    """Separate compiler versions/pins; Cargo tracks sources and build flags within a pool."""
    result = hashlib.sha256(b'breenix-metal-targets-v1\0')
    for workspace in (repo, repo / 'userspace/programs', repo / 'libs/libbreenix-libc'):
        result.update(subprocess.check_output(['rustc', '-Vv'], cwd=workspace))
        compiler = Path(subprocess.check_output(['rustup', 'which', 'rustc'], cwd=workspace, text=True).strip())
        result.update(digest(compiler).encode())
        result.update(subprocess.check_output(['cargo', '-V'], cwd=workspace))
    for name in ('rust-fork.toml', 'x86_64-breenix.json', 'x86_64-breenix-c.json',
                 'toolchain/targets/e6/std-thread-stack-min.patch'):
        path = repo / name
        result.update(name.encode() + b'\0')
        result.update(path.read_bytes() if path.exists() else b'<absent>')
    return result.hexdigest()


def metal_source_times(repo, targets):
    """Fresh clones get new mtimes even for unchanged files. Compare bytes before reusing times.

    Changed inputs get a time *after* acquiring the target lease, not the clone's
    earlier checkout time: another build may have finished while this one waited.
    Save before compiling so a failed/cancelled build cannot associate old times
    with different bytes on its next attempt. Cargo still owns all freshness decisions.
    """
    record = targets / 'source-times.json'
    previous = json.loads(record.read_text()) if record.exists() else {}
    names = tracked(repo, 'userspace', 'userland', 'libs', 'toolchain/corpus/cases', '.cargo', 'Cargo.toml', 'Cargo.lock',
                    'rust-fork.toml', 'rust-toolchain.toml',
                    'x86_64-breenix.json', 'x86_64-breenix-c.json', *CONSOLE_PICTURE_SOURCES)
    inputs = {repo / os.fsdecode(name) for name in names}
    inputs.update(repo / name for name in ('userspace/programs/Cargo.lock', 'libs/libbreenix-libc/Cargo.lock'))
    fork = repo / 'rust-fork'
    inputs.update(path for path in fork.rglob('*') if 'target' not in path.relative_to(fork).parts)
    current = {}
    now = time.time_ns()
    for path in sorted(inputs):
        if not path.is_file() or path.is_symlink():
            continue
        name = str(path.relative_to(repo))
        checksum = digest(path)
        old = previous.get(name)
        if name == 'userspace/programs/linker.ld' and (not old or old[0] != checksum):
            # Historical commits may lack build.rs's linker dependency. Their
            # stable -T path cannot make Cargo notice changed linker contents.
            shutil.rmtree(targets / 'programs', ignore_errors=True)
            (targets / 'programs').mkdir(parents=True)
        timestamp = old[1] if old and old[0] == checksum else now
        os.utime(path, ns=(timestamp, timestamp))
        current[name] = [checksum, timestamp]
    temporary = record.with_suffix('.tmp')
    temporary.write_text(json.dumps(current, sort_keys=True) + '\n')
    temporary.replace(record)


def metal_retire_binaries(repo, targets):
    """Older installers must not find executables for removed Cargo targets."""
    workspace = repo / 'userspace/programs'
    metadata = json.loads(subprocess.check_output(
        ['cargo', 'metadata', '--no-deps', '--format-version', '1'], cwd=workspace))
    names = {target['name'] for package in metadata['packages']
             if Path(package['manifest_path']).resolve() == (workspace / 'Cargo.toml').resolve()
             for target in package['targets'] if 'bin' in target['kind']}
    for path in (targets / 'programs/x86_64-breenix/release').glob('*'):
        if path.is_file() and path.name not in names:
            with path.open('rb') as handle:
                executable = handle.read(4) == b'\x7fELF'
            if executable:
                path.unlink()


def metal_incremental_build(repo, logs, root):
    cache_key = metal_toolchain_key(repo)
    targets = root / 'metal-targets' / cache_key
    with tree_cache.lease(root, 'metal-targets-' + cache_key):
        for name in ('programs', 'libc'):
            (targets / name).mkdir(parents=True, exist_ok=True)
        metal_source_times(repo, targets)
        metal_retire_binaries(repo, targets)
        print(f'[gate-cache] incremental targets={cache_key}', flush=True)
        try:
            build(repo, logs, 'metal', targets=targets)
        finally:
            os.utime(targets, None)


def metal_build(repo, logs, root, input_key):
    """Exact artifacts on a hit; leased incremental Cargo targets on a miss.

    Metal entries never become the x86 gate's clean-verified entries.
    """
    cache_key = metal_cache_key(input_key)
    entry = root / 'metal-artifacts' / cache_key
    with tree_cache.lease(root, 'metal-artifacts-' + cache_key):
        start = time.monotonic()
        if (entry / 'built-once.json').exists():
            manifest = cached_manifest(entry, 'built-once.json', cache_key)
            install(entry, repo, manifest)
            os.utime(entry, None)
            print(f'[gate-cache] HIT key={cache_key} built-once=true', flush=True)
            tree_cache.phase('userspace-cache', start)
            return
        print(f'[gate-cache] MISS key={cache_key} metal', flush=True)
        tree_cache.prune(root, protected=(repo, entry), reserve=0)
        if entry.exists():
            shutil.rmtree(entry)
        entry.mkdir(parents=True)
        for elf in (repo / 'userspace/programs').glob('*.elf'):
            elf.unlink()
        metal_incremental_build(repo, logs, root)
        manifest = inventory(repo)
        for name in manifest:
            target = entry / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(repo / name, target)
        if key(repo) != input_key:
            raise RuntimeError('userspace inputs changed during build; refusing cache publication')
        (entry / 'built-once.json').write_text(json.dumps(manifest, sort_keys=True) + '\n')
        print(f'[gate-cache] BUILT-ONCE key={cache_key} files={len(manifest)}', flush=True)
        tree_cache.phase('userspace-build-once', start)


def share_test_ssh_key(entry):
    """create_ext2_disk.sh takes the image's test-only SSH key pair from this private directory, making it once."""
    directory = entry / 'test-ssh'
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.environ['BREENIX_TEST_SSH_KEY_DIR'] = str(directory)


def main():
    arguments = sys.argv[1:]
    metal = arguments[:1] == ['--metal']
    repo, logs = map(Path, arguments[1:] if metal else arguments)
    if (repo / 'userland').is_symlink() and not (repo / 'userland').exists():
        subprocess.run([str(repo / 'scripts/lanes.py'), 'wonderland'], check=True)
    if (repo / 'guskit').is_symlink() and not (repo / 'guskit').exists():
        subprocess.run([str(repo / 'scripts/lanes.py'), 'guskit'], check=True)
    if metal and sys.platform == 'darwin':
        # No Linux mount namespaces on macOS. One private, clean build, with
        # the same warning refusal and disk builders, without publishing a
        # clean-comparing gate cache entry.
        build(repo, logs, 'metal-mac')
        return
    if 'BREENIX_GATE_CACHE_DIR' in os.environ and sys.platform != 'linux':
        raise RuntimeError('artifact reuse requires Linux private mount namespaces')
    if metal and 'BREENIX_GATE_CACHE_DIR' not in os.environ:
        raise RuntimeError('a metal build needs its build container\'s cache directory')
    if not metal and (os.environ.get('BREENIX_GATE_FRESH') == '1' or 'BREENIX_GATE_CACHE_DIR' not in os.environ):
        if 'BREENIX_GATE_CACHE_DIR' in os.environ:
            verified = Path(os.environ['BREENIX_GATE_CACHE_DIR']) / 'artifacts' / key(repo)
            if (verified / 'verified.json').exists():
                # The image's test-only SSH key is random; the verified entry keeps the one its disks carry.
                share_test_ssh_key(verified)
        build_slot(True)
        build(repo, logs, 'uncached')
        build_slot(False)
        if 'BREENIX_GATE_CACHE_DIR' in os.environ:
            # The requested cold comparisons also check relocation to a fresh
            # clone, rather than assuming path remapping made ELFs portable.
            root = Path(os.environ['BREENIX_GATE_CACHE_DIR'])
            with tree_cache.timing('fresh-cache-comparison'):
                cache_key = key(repo)
                entry = root / 'artifacts' / cache_key
                with tree_cache.lease(root, 'artifacts-' + cache_key):
                    if not (entry / 'verified.json').exists():
                        raise RuntimeError('fresh comparison requires a verified cache entry; run cached preparation first')
                    if (entry / 'verified.json').exists():
                        manifest = json.loads((entry / 'verified.json').read_text())
                        actual = inventory(repo)
                        if actual != manifest:
                            differences = sorted(name for name in manifest.keys() | actual.keys()
                                                 if manifest.get(name) != actual.get(name))
                            raise RuntimeError(f'fresh checkout artifacts differ from verified cache: {differences}')
                        print(f'[gate-cache] FRESH key={cache_key} matches-verified=true', flush=True)
        return
    root = Path(os.environ['BREENIX_GATE_CACHE_DIR'])
    cache_key = resolve_key(repo, logs)
    if metal:
        try:
            return metal_build(repo, logs, root, cache_key)
        finally:
            # Bound targets and artifacts even after failure. Active leases are
            # retained; the last finisher evicts the temporary budget overrun.
            try:
                tree_cache.prune(root, protected=(repo,), reserve=0, required=False)
            except Exception as error:
                print(f'[gate-cache] cleanup prune failed: {error}', file=sys.stderr, flush=True)
    entry = root / 'artifacts' / cache_key
    wait = time.monotonic()
    with tree_cache.lease(root, 'artifacts-' + cache_key):
        tree_cache.phase('artifact-slot-wait', wait)
        start = time.monotonic()
        if (entry / 'verified.json').exists():
            manifest = cached_manifest(entry, 'verified.json', cache_key)
            install(entry, repo, manifest)
            os.utime(entry, None)
            print(f'[gate-cache] HIT key={cache_key} clean-verified=true', flush=True)
            tree_cache.phase('userspace-cache', start)
            return
        print(f'[gate-cache] MISS key={cache_key}', flush=True)
        tree_cache.prune(root, protected=(repo, entry), reserve=0)
        # Never leave a partly published key after a cancelled build.
        if entry.exists():
            shutil.rmtree(entry)
        entry.parent.mkdir(parents=True, exist_ok=True)
        entry.mkdir()
        # Both builds, and later fresh comparisons, make their disks with this entry's test-only SSH key.
        share_test_ssh_key(entry)
        staging = entry
        for elf in (repo / 'userspace/programs').glob('*.elf'):
            elf.unlink()
        build_slot(True)
        build(repo, logs, 'candidate')
        manifest = inventory(repo)
        for name in manifest:
            target = staging / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(repo / name, target)
        # Same paths/flags, empty Cargo target directories, fresh ELFs/disks.
        # Cargo homes stay private to this supervisor, as required by #1130.
        for target in ('userspace/programs/target', 'libs/libbreenix-libc/target'):
            shutil.rmtree(repo / target, ignore_errors=True)
        for elf in (repo / 'userspace/programs').glob('*.elf'):
            elf.unlink()
        build(repo, logs, 'clean-verification')
        build_slot(False)
        actual = inventory(repo)
        if actual != manifest:
            differences = sorted(name for name in manifest.keys() | actual.keys() if manifest.get(name) != actual.get(name))
            raise RuntimeError(f'cached candidate differs from clean build: {differences}')
        if key(repo) != cache_key:
            raise RuntimeError('userspace inputs changed during build; refusing cache publication')
        (staging / 'verified.json').write_text(json.dumps(manifest, sort_keys=True) + '\n')
        print(f'[gate-cache] VERIFIED key={cache_key} files={len(manifest)} byte-identical=true', flush=True)
        tree_cache.phase('cache-verification', start)


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f'GATE: FAIL ({error})', flush=True)
        sys.exit(1)
