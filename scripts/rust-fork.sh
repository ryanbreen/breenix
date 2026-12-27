#!/usr/bin/env bash
# Materialize and validate the pinned Breenix Rust library, independently of rustc.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
exec python3 - "$ROOT" "$@" <<'PY'
import contextlib
import os
import hashlib
import json
import shutil
from pathlib import Path
import re
import subprocess
import sys
import tomllib

root = Path(sys.argv[1])
RELEASE_BRANCH = 'breenix-target'
# The library's license texts, which the SDK has (scripts/build-sdk.sh).
TEXTS = ('COPYRIGHT', 'LICENSE-APACHE', 'LICENSE-MIT')
# E6 builds std with the repository's overlay on the pinned library (toolchain/targets/e6).
OVERLAY = root / 'toolchain/targets/e6/std-thread-stack-min.patch'
pin = tomllib.loads((root / 'rust-fork.toml').read_text())
hosted = {**pin, **pin['hosted']} if 'hosted' in pin else None

def git(where, *args):
    return subprocess.check_output(['git', '-C', str(where), *args], text=True).strip()

def run(where, *args):
    subprocess.run(['git', '-C', str(where), *args], check=True)

def fingerprint(directory):
    digest = hashlib.sha256()
    for path in sorted(directory.rglob('*')):
        if path.is_file() and path.name != '.rust-fork-snapshot.json':
            digest.update(str(path.relative_to(directory)).encode() + b'\0' + path.read_bytes() + b'\0')
    return digest.hexdigest()

def archive(source, commit, destination, *paths, prefix=''):
    command = ['git', '-C', str(source), 'archive', '--format=tar']
    if prefix:
        command += ['--prefix=' + prefix]
    command += [commit, *paths]
    with subprocess.Popen(command, stdout=subprocess.PIPE) as producer:
        result = subprocess.run(['tar', '-xf', '-', '-C', str(destination)], stdin=producer.stdout)
        producer.stdout.close()
        if producer.wait() != 0 or result.returncode != 0:
            raise RuntimeError('failed to archive the pinned Rust library')

def present(where, commit):
    return subprocess.run(['git', '-C', str(where), 'cat-file', '-e', commit + '^{commit}'], capture_output=True).returncode == 0

def fetch_pin(source, pin):
    # Fetch the pinned commit itself, and only when the clone lacks it: a lane pin need not be
    # a branch tip, a gate with the commit at hand needs no network, and concurrent gates
    # sharing the clone write no refs.
    if not present(source, pin['commit']):
        run(source, 'fetch', '--quiet', '--no-write-fetch-head', pin['repo'], pin['commit'])
    if not present(source, pin['commit']):
        raise RuntimeError('fork pin ' + pin['commit'] + ' is not in ' + pin['repo'])

def check_reachable(source, pin):
    # Fetch the named branch into a private ref so the answer reflects the published fork.
    ref = 'refs/rust-fork-check/' + str(os.getpid())
    run(source, 'fetch', '--quiet', '--no-write-fetch-head', pin['repo'], '+refs/heads/' + pin['branch'] + ':' + ref)
    try:
        reachable = subprocess.run(['git', '-C', str(source), 'merge-base', '--is-ancestor', pin['commit'], ref], capture_output=True).returncode == 0
    finally:
        run(source, 'update-ref', '-d', ref)
    if not reachable:
        raise RuntimeError('fork pin ' + pin['commit'] + ' is not reachable from ' + pin['branch'] + ' in ' + pin['repo'])
    print('Rust fork pin is reachable from ' + pin['branch'])

def hosted_checkout(checkout):
    return checkout.with_name(checkout.name + '-hosted')

def overlay_digest():
    return hashlib.sha256(OVERLAY.read_bytes()).hexdigest()

def matches(receipt, item):
    """Whether a snapshot still holds the pin and the overlay, unmodified."""
    if not receipt.exists():
        return False
    metadata = json.loads(receipt.read_text())
    return (metadata.get('commit'), metadata.get('overlay')) == (item['commit'], overlay_digest()) \
        and fingerprint(receipt.parent) == metadata['digest']

def snapshot(source, destination, pin):
    if destination.exists():
        shutil.rmtree(destination)
    destination.mkdir(parents=True)
    archive(source, pin['commit'], destination, 'library', *TEXTS)
    for row in git(source, 'ls-tree', '-r', pin['commit'], 'library').splitlines():
        entry, path = row.split('\t', 1)
        if entry.startswith('160000 '):
            archive(source / path, entry.split()[2], destination, prefix=path + '/')
    # A snapshot is the library E6 builds: the pin plus the overlay, fingerprinted together.
    subprocess.run(['git', 'apply', '--no-index', str(OVERLAY)], cwd=destination / 'library', check=True)
    metadata = dict(commit=pin['commit'], rust=git(source, 'show', pin['commit'] + ':src/version'),
                    overlay=overlay_digest(), digest=fingerprint(destination))
    (destination / '.rust-fork-snapshot.json').write_text(json.dumps(metadata) + '\n')
    print('Archived Breenix Rust fork ' + pin['commit'])

try:
    pins = [pin, hosted] if hosted else [pin]
    if any(not re.fullmatch(r'[0-9a-f]{40}', item['commit']) for item in pins):
        raise RuntimeError('fork pin must be a full commit SHA')
    command = sys.argv[2] if len(sys.argv) > 2 else 'verify'
    checkout = root / 'rust-fork'
    if command == 'snapshot':
        if len(sys.argv) != 5:
            raise RuntimeError('usage: rust-fork.sh snapshot SOURCE DESTINATION')
        source, destination = map(Path, sys.argv[3:])
        for item in pins:
            fetch_pin(source, item)
        snapshot(source, destination, pin)
        if hosted:
            snapshot(source, hosted_checkout(destination), hosted)
        sys.exit(0)
    if command == 'sync':
        args = sys.argv[3:]
        with_llvm = '--with-llvm' in args
        if with_llvm:
            args.remove('--with-llvm')
        if args and (len(args) != 2 or args[0] != '--branch'):
            raise RuntimeError('usage: rust-fork.sh sync [--with-llvm] [--branch rust-std/<lane>]')
        # Resolve a pre-existing shared link before replacing it. Never change its target.
        source = os.environ.get('BREENIX_RUST_FORK_SOURCE')
        if source is None and checkout.exists():
            source = str(checkout.resolve())
        if source is None:
            for row in git(root, 'worktree', 'list', '--porcelain').splitlines():
                if row.startswith('worktree '):
                    candidate = Path(row[9:]) / 'rust-fork'
                    if candidate.exists() and candidate.resolve() != checkout:
                        source = str(candidate.resolve())
                        break
        if source is None:
            raise RuntimeError('set BREENIX_RUST_FORK_SOURCE to the canonical Rust clone')
        source = Path(source).resolve()
        for item in pins:
            fetch_pin(source, item)
        if checkout.is_symlink():
            checkout.unlink()
        if not checkout.exists():
            branch = ['-b', args[1]] if args else ['--detach']
            run(source, 'worktree', 'add', '--no-checkout', *branch, str(checkout), pin['commit'])
            run(checkout, 'sparse-checkout', 'set', 'library')
            run(checkout, 'checkout')
        else:
            if git(checkout, 'status', '--porcelain'):
                raise RuntimeError('refusing to replace a dirty fork worktree')
            if git(checkout, 'rev-parse', 'HEAD') != pin['commit']:
                run(checkout, 'checkout', '--detach', pin['commit'])
        modules = [row.split('\t', 1)[1] for row in git(checkout, 'ls-tree', '-r', 'HEAD', 'library').splitlines() if row.startswith('160000 ')]
        if with_llvm:
            sparse = subprocess.run(['git', '-C', str(checkout), 'config', '--bool', 'core.sparseCheckout'],
                                    capture_output=True, text=True)
            if sparse.stdout.strip() == 'true':
                # A gitlink is not a directory until the submodule is populated.
                run(checkout, 'sparse-checkout', 'add', '--skip-checks', 'compiler', 'src/llvm-project')
            modules.append('src/llvm-project')
        if modules:
            run(checkout, 'submodule', 'update', '--init', '--depth', '1', *modules)
        # A new snapshot has new file times, and Cargo then rebuilds the hosted library.
        if hosted and not matches(hosted_checkout(checkout) / '.rust-fork-snapshot.json', hosted):
            snapshot(checkout, hosted_checkout(checkout), hosted)
    elif command in ('check-reachable', 'check-release'):
        # Main may only name a fork commit on the fork's integration branch; lanes name their own.
        for item in pins:
            if command == 'check-release' and item['branch'] != RELEASE_BRANCH:
                raise RuntimeError('main may only pin a commit on ' + RELEASE_BRANCH + '; rust-fork.toml names ' + item['branch'])
        for item in pins:
            check_reachable(Path(os.environ.get('BREENIX_RUST_FORK_SOURCE', str(checkout))), item)
        sys.exit(0)
    elif command == 'e6-library':
        # Print an overlaid library for the build. A snapshot already is one. A development
        # worktree is snapshotted into rust-fork-e6, beside libs/ as the library's libc patch
        # requires, and reused while that snapshot still matches the pins and the overlay.
        library = Path(os.environ.get('BREENIX_RUST_FORK_LIBRARY', str(checkout / 'library'))).resolve()
        if not (library.parent / '.rust-fork-snapshot.json').exists():
            if os.environ.get('BREENIX_RUST_FORK_DEV') == '1':
                raise RuntimeError('an unpinned development fork has no E6 snapshot; commit and pin it')
            subprocess.run([str(root / 'scripts/rust-fork.sh'), 'verify'], check=True, stdout=subprocess.DEVNULL)
            destination = root / 'rust-fork-e6'
            current = destination / '.rust-fork-snapshot.json'
            hosted_current = hosted_checkout(destination) / '.rust-fork-snapshot.json'
            if not matches(current, pin) or (hosted and not matches(hosted_current, hosted)):
                # Standard output carries only the library path.
                with contextlib.redirect_stdout(sys.stderr):
                    snapshot(library.parent, destination, pin)
                    if hosted:
                        snapshot(library.parent, hosted_checkout(destination), hosted)
            library = destination / 'library'
        subprocess.run([str(root / 'scripts/rust-fork.sh'), 'verify'], check=True, stdout=subprocess.DEVNULL,
                       env=dict(os.environ, BREENIX_RUST_FORK_LIBRARY=str(library)))
        print(library)
        sys.exit(0)
    elif command not in ('verify', 'hosted-library'):
        raise RuntimeError('usage: rust-fork.sh sync|verify|hosted-library|e6-library|check-reachable|check-release')

    library = Path(os.environ.get('BREENIX_RUST_FORK_LIBRARY', str(checkout / 'library'))).resolve()
    if command == 'hosted-library':
        if not hosted:
            raise RuntimeError('rust-fork.toml has no hosted pin')
        pin = hosted
        library = hosted_checkout(library.parent) / 'library'
    fork = library.parent
    if not (library / 'std/Cargo.toml').is_file():
        raise RuntimeError('Breenix Rust library is missing; run scripts/rust-fork.sh sync')
    receipt = fork / '.rust-fork-snapshot.json'
    if receipt.exists():
        metadata = json.loads(receipt.read_text())
        head = metadata['commit']
        version = metadata['rust']
        if fingerprint(fork) != metadata['digest']:
            raise RuntimeError('Rust fork archive was modified after snapshot')
        if metadata.get('overlay') != overlay_digest():
            raise RuntimeError('Rust fork snapshot lacks the current E6 std overlay; take a new snapshot')
    else:
        head = git(fork, 'rev-parse', 'HEAD')
        version = git(fork, 'show', 'HEAD:src/version')
        if git(fork, 'status', '--porcelain', '--untracked-files=all'):
            raise RuntimeError('Rust fork worktree is dirty; commit the changes before building')
    if head != pin['commit']:
        if os.environ.get('BREENIX_RUST_FORK_DEV') != '1':
            raise RuntimeError('Rust fork HEAD does not match rust-fork.toml')
        run(fork, 'merge-base', '--is-ancestor', pin['commit'], head)
        print('UNPINNED Rust fork development build; boot is not acceptance evidence', file=sys.stderr)
    manifest = tomllib.loads((library / 'Cargo.toml').read_text())
    binding = (library / manifest['patch']['crates-io']['libc']['path']).resolve()
    if binding != (root / 'libs/libc').resolve():
        raise RuntimeError('Rust fork libc patch must resolve to this Breenix checkout; run sync')
    # Sparse worktrees omit src/version, so read the committed version through git.
    if version != pin['rust']:
        raise RuntimeError('Rust library version does not match rust-fork.toml')
    print(library if command == 'hosted-library' else 'Breenix Rust fork ' + head)
except (RuntimeError, OSError, KeyError, subprocess.CalledProcessError) as error:
    print('rust-fork: ' + str(error), file=sys.stderr)
    sys.exit(1)
PY
