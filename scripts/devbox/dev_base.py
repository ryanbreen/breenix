"""Build the x86 dev image's userland with the compiler and the Rust library of bcargo, and this commit's C library."""

from fnmatch import fnmatchcase
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

from rust_host_stage import ROOT, sha256
from userland_programs import program_name
from userspace_generation import require_e6_libc

sys.path.insert(0, str(ROOT / 'userspace/programs'))
from build_plan import WORKSPACES, metadata, package_calls

# The durable home of the pinned Mac twins: pinned-inputs holds files named by their
# SHA-256, and toolchain/ holds the compiler closure extracted from its stored archive.
STORE = Path.home() / '.local/share/breenix'
RECORD = 'toolchain/rust-host/e6/x86_64.json'
OVERLAY = 'toolchain/targets/e6/std-thread-stack-min.patch'
# What the Rust library is compiled from besides the fork, its overlay, and the target. Nothing else in the crate counts.
LIBC_CRATE = ('libs/libc/Cargo.toml', 'libs/libc/build.rs', 'libs/libc/src')


def members(group):
    workspace = ROOT / group
    for member in tomllib.loads((workspace / 'Cargo.toml').read_text())['workspace']['members']:
        yield workspace / member


def programs(groups=WORKSPACES):
    rules = [line.split() for line in (ROOT / 'libs/libbreenix/src/layout.tsv').read_text().splitlines()
             if line.startswith('bin ')]
    for directory in (member for group in groups for member in members(group)):
        name = program_name(directory / 'Cargo.toml')
        if name is None:
            continue
        for _, pattern, dest, mode, gid in rules:
            if fnmatchcase(name, pattern):
                yield name, f'/{dest}/{name}', mode, int(gid)
                break
        else:
            raise ValueError(f'no binary layout for {name}')


def inputs():
    # The paired builder receives the Mac executables and their receipts.
    # Bind it to the actual source bytes, including btest's include_str! input.
    files = [*(f'{group}/Cargo.toml' for group in WORKSPACES), 'libs/libbreenix/src/layout.tsv',
             'scripts/devbox/dev_base.py', 'scripts/userland_programs.py', 'userspace/programs/build_plan.py',
             'toolchain/Cargo.toml', 'toolchain/Cargo.lock', 'rust-fork.toml']
    files += ['userspace/commands/btest/bootstrap/bcargo', 'userspace/commands/btest/bootstrap/workspace.sh']
    files += [f'toolchain/rust-host/{stage}/x86_64.json' for stage in ('k5', 'k7', 'e6')]
    files.append('toolchain/rust-host/devbox-mac.json')
    packages = [member for group in WORKSPACES for member in members(group)]
    packages += [ROOT / 'toolchain/bld', ROOT / 'toolchain/bobj']
    packages.extend(ROOT / 'libs' / name for name in ('libbreenix', 'libbreenix-libc', 'input-abi', 'gpu-abi', 'breengel-abi'))
    # gpu-abi has a link to these files, which rglob does not follow.
    files += [str(p.relative_to(ROOT)) for p in (ROOT / 'libs/gpu-abi/src/breengel').glob('*.rs')]
    files.append('userspace/programs/linker.ld')
    # All that require_pinned_std compares, so that commands from before a change of it are not taken for this commit's.
    files += [OVERLAY, 'x86_64-breenix.json', *LIBC_CRATE[:2]]
    files.extend(str(p.relative_to(ROOT)) for p in (ROOT / LIBC_CRATE[2]).rglob('*') if p.is_file())
    for package in packages:
        files.append(str((package / 'Cargo.toml').relative_to(ROOT)))
        files.extend(str(p.relative_to(ROOT)) for p in (package / 'src').rglob('*') if p.is_file())
    digest = hashlib.sha256()
    for name in sorted(files):
        digest.update(f'{sha256(ROOT / name)}  {name}\n'.encode())
    return digest.hexdigest()


def sources():
    """The SHA-256 of each file that the linker or a program can be compiled from."""
    found = {}
    for top in (*WORKSPACES, 'libs', 'libs/libvt', 'toolchain/bld', 'toolchain/bobj', 'toolchain/elfcheck'):
        for directory, below, names in os.walk(ROOT / top):
            # Only tests read a suite, which has nine of ten files here.
            below[:] = [name for name in below if name not in ('target', 'suite')]
            for name in names:
                path = Path(directory, name)
                if path.is_file():
                    found[str(path.relative_to(ROOT))] = sha256(path)
    return found


def save(record, digests):
    draft = record.with_suffix('.tmp')
    draft.write_text(json.dumps(digests, indent=0) + '\n')
    draft.replace(record)


def show_changes(out):
    """Give each source that differs from the last build's a new time, and return what this build reads.

    Cargo compares times, not bytes. A file put back from a copy that kept its old time
    would otherwise leave the programs that were built from the bytes it replaced.
    """
    record = out / 'sources.json'
    digests = sources()
    if record.is_file():
        built = json.loads(record.read_text())
        for name, digest in digests.items():
            if built.get(name) != digest:
                os.utime(ROOT / name)
    else:
        # Nothing says what these were built from.
        for outputs in ('.host', 'guest'):
            shutil.rmtree(out / outputs, ignore_errors=True)
    # Before Cargo runs, because a build that fails also leaves outputs.
    save(record, digests)
    return digests


def mac_twins():
    """Return the pinned Mac rustc and Cargo.

    BREENIX_MAC_RUSTC and BREENIX_MAC_CARGO select them. Otherwise Cargo is the store's
    copy named by the K7 pin, and rustc runs from the K5 closure archive named by
    devbox-mac.json, extracted once beside the store. The caller checks both digests.
    """
    rustc, cargo = os.environ.get('BREENIX_MAC_RUSTC'), os.environ.get('BREENIX_MAC_CARGO')
    records = ROOT / 'toolchain/rust-host'

    def stored(digest, record):
        path = STORE / 'pinned-inputs' / digest
        if not path.is_file() or sha256(path) != digest:
            raise ValueError(f'{path} is missing or differs from {record}; set BREENIX_MAC_RUSTC '
                             'and BREENIX_MAC_CARGO, or supply its target/dev-base via BREENIX_DEV_BASE')
        return path

    if not cargo:
        pin = json.loads((records / 'k7/x86_64.json').read_text())['mac_cargo_sha256']
        cargo = stored(pin, 'k7/x86_64.json')
    if not rustc:
        closure = json.loads((records / 'devbox-mac.json').read_text())['mac_rustc_closure_sha256']
        tree = STORE / 'toolchain/k5-mac' / closure
        if not tree.is_dir():
            archive = stored(closure, 'devbox-mac.json')
            tree.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(dir=tree.parent) as draft:
                with tarfile.open(archive) as tar:
                    tar.extractall(Path(draft) / 'tree', filter='data')
                (Path(draft) / 'tree').replace(tree)
        rustc = tree / 'bin/rustc'
    return Path(rustc).resolve(), Path(cargo).resolve()


def require_pinned_std():
    """Stop if the toolchain's Rust library, which only a new toolchain replaces, is from other sources than this
    commit's. The C library and the linker script need no such check: each build takes this commit's own."""
    record = json.loads((ROOT / RECORD).read_text())
    built, pinned = record['fork']['commit'], tomllib.loads((ROOT / 'rust-fork.toml').read_text())['commit']
    why = None
    if built != pinned:
        why = f'is commit {built[:8]}, but rust-fork.toml pins {pinned[:8]}'
    elif record['fork']['overlay_sha256'] != sha256(ROOT / OVERLAY):
        why = f'is from before a change of {OVERLAY}'
    elif record['targets']['targets/x86_64-breenix.json'] != sha256(ROOT / 'x86_64-breenix.json'):
        why = 'is from before a change of x86_64-breenix.json'
    else:
        git = ['git', '-C', ROOT]
        made = subprocess.check_output([*git, 'log', '-1', '--format=%H', '--', RECORD], text=True).strip()
        # Without a commit the record itself is new.
        if made and subprocess.run([*git, 'diff', '--quiet', made, '--', *LIBC_CRATE]).returncode:
            why = 'is from before a change of libs/libc'
    if why:
        raise ValueError(f'the x86-64 Rust library {why}. This makes a new toolchain: scripts/devbox/toolchain.py renew')


def link_inputs(out):
    """Build this commit's C library, and return the directory with it and the linker script.

    The toolchain has both too, for what is compiled on a machine, but only as they were when it was made. The recipe
    is that of userspace/programs/build.sh, whose own archive is being written while this runs."""
    wrapper = ROOT / 'userspace/programs/image-rustc.py'
    crate, target = ROOT / 'libs/libbreenix-libc', out / '.libc'
    env = {name: value for name, value in os.environ.items() if name not in ('RUSTFLAGS', 'CARGO_TARGET_DIR')}
    env.update(RUSTC_WRAPPER=str(wrapper), CARGO_ENCODED_RUSTFLAGS=f'-Cmetadata=image_{sha256(wrapper)}')
    subprocess.run(['cargo', 'build', '--release', '--target', ROOT / 'x86_64-breenix.json', '--target-dir', target],
                   cwd=crate, env=env, stdout=sys.stderr, check=True)
    built = target / 'x86_64-breenix/release/libc.a'
    tools = subprocess.check_output([ROOT / 'scripts/breenix-cc', '--arch', 'x86_64', '--tool-dir'], text=True).strip()
    # It keeps the time of an archive that has the same bytes as the last build's.
    subprocess.run([sys.executable, ROOT / 'scripts/libc-clean-archive.py', '--archive', built, '--tool-dir', tools],
                   stdout=sys.stderr, check=True)
    require_e6_libc(built)
    link = out / '.link'  # Commands have the names without a dot.
    link.mkdir(exist_ok=True)
    for source in (built, ROOT / 'userspace/programs/linker.ld'):
        if not (link / source.name).is_file() or sha256(link / source.name) != sha256(source):
            shutil.copyfile(source, link / source.name)
    return link


def build(version, manifest, only=()):
    """Build the commands, or the ones that `only` names, and return the directory with them."""
    require_pinned_std()
    target = 'x86_64-breenix'
    out = ROOT / 'target/dev-base'
    out.mkdir(parents=True, exist_ok=True)
    stamp = inputs()
    rustc, cargo = mac_twins()
    for path, stage, key in ((rustc, 'k5', 'mac_rustc_sha256'), (cargo, 'k7', 'mac_cargo_sha256')):
        record = ROOT / 'toolchain/rust-host' / stage / 'x86_64.json'
        if sha256(path) != json.loads(record.read_text())[key]:
            raise ValueError(f'{path} differs from {stage} Mac twin')
    # Only the manifest crosses into a paired builder. On the Mac check
    # the actual link inputs before letting rustc choose an rlib.
    spec = version / 'targets' / f'{target}.json'
    rlibs = version / 'sysroot/lib/rustlib' / target / 'lib'
    files = manifest['files']
    expected = {version / name for name in files if name.startswith(f'sysroot/lib/rustlib/{target}/lib/')}
    if set(rlibs.iterdir()) != expected:
        raise ValueError('unexpected tool sysroot contents')
    for path in (spec, *expected):
        if sha256(path) != files[str(path.relative_to(version))]['sha256']:
            raise ValueError(f'{path} differs from the pinned toolchain')

    building = show_changes(out)
    # Keep the native linker build outside the guest command namespace.
    linker_target = out / '.host'
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS='-Dwarnings')
    subprocess.run(['cargo', 'build', '--offline', '--release', '-p', 'bld', '-Zunstable-options',
                    f'--lockfile-path={linker_target}/Cargo.lock',  # See toolchain/Cargo.toml.
                    '--bin', 'bld', '--manifest-path', ROOT / 'toolchain/Cargo.toml',
                    '--target-dir', linker_target], cwd=ROOT, env=env, check=True)
    linker = linker_target / 'release/bld'
    link = link_inputs(out)
    flags = [f'--sysroot={version}/sysroot', f'-Clinker={linker}',
             f'-Clink-arg=-T{link}/linker.ld', f'-Lnative={link}',
             '-Clink-arg=--allow-multiple-definition', '-Cdefault-linker-libraries=no',
             f'--remap-path-prefix={ROOT}=/breenix-src', '-Dwarnings']
    # Match bcargo's clean environment and offline release profile. The wrapper tells Cargo what the linker reads, so
    # that a changed C library reaches a program whose own sources are the same.
    env = dict(PATH=os.environ['PATH'], HOME=os.environ['HOME'], CARGO_HOME=str(out / 'cargo'),
               RUSTC_WRAPPER=str(ROOT / 'userspace/programs/image-rustc.py'), BREENIX_LINK_INPUTS_ONLY='1',
               RUSTC=str(rustc), RUST_TARGET_PATH=str(spec.parent), CARGO_TERM_COLOR='never',
               CARGO_PROFILE_RELEASE_LTO='off', CARGO_PROFILE_RELEASE_CODEGEN_UNITS='1')
    if jobs := os.environ.get('CARGO_BUILD_JOBS'):
        env['CARGO_BUILD_JOBS'] = jobs
    # Cargo finds what a changed source reaches (show_changes), but does not see a changed linker.
    guest = out / 'guest' / sha256(linker)
    # btest install builds one package at a time. Packages that agree on the features of
    # what they share build the same programs in one call.
    # Cargo compiles everything again in a workspace at another path, so each build uses these.
    top = out / 'dev-base-workspace'
    shutil.rmtree(top, ignore_errors=True)
    calls = []
    for group in WORKSPACES:
        packages = metadata(f'{group}/Cargo.toml')['packages']  # Writes its lock file.
        view = top / Path(group).name
        view.mkdir(parents=True)
        subprocess.run(['/bin/sh', ROOT / 'userspace/commands/btest/bootstrap/workspace.sh', ROOT, group, view],
                       check=True)
        calls += [(view, names) for _, names in
                  package_calls(group, packages, [name for name, _, _, _ in programs([group])
                                                  if not only or name in only])]
    try:
        for view, names in calls:
            # The two workspaces give a crate they share the same output name and other flags. In one
            # directory each would replace the other's, and every build would compile everything.
            outputs = guest / view.name
            # rustc can embed the absolute path of an inlined panic location.
            env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join([*flags, f'--remap-path-prefix={view}=/breenix-src'])
            subprocess.run([cargo, 'build', '--offline', '--frozen', '--release',
                            *(f'--package={name}' for name in names),
                            '--manifest-path', view / 'Cargo.toml', '--target', spec,
                            '--target-dir', outputs], cwd=out, env=env, check=True)
            for name in names:
                program = (outputs / target / 'release' / name).read_bytes()
                if top.name.encode() in program:
                    raise ValueError(f'{name} embeds the temporary workspace path')
                (out / name).write_bytes(program)
                (out / f'{name}.sha256').write_text(f'{stamp} {hashlib.sha256(program).hexdigest()}\n')
    finally:
        shutil.rmtree(top)
        # Cargo may have read either version of a file that changed meanwhile.
        if (after := sources()) != building:
            save(out / 'sources.json', {name: digest for name, digest in after.items()
                                        if building.get(name) == digest})
    if stamp != inputs():
        raise ValueError('dev base sources changed during build')
    return out


def prebuilt(directory, name='btest', stamp=None):
    binary = directory / name
    if (directory / f'{name}.sha256').read_text() != f'{stamp or inputs()} {sha256(binary)}\n':
        raise ValueError(f'Mac {name} differs from its receipt or this checkout')
    return binary
