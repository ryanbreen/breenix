#!/usr/bin/env python3
"""Six permanent folders to build in, whose target folders stay warm (docs/lanes.md).

  lanes.py run --task WORDS (--branch NAME | --commit REF) [--wonderland W] -- COMMAND...
  lanes.py wonderland [W]
  lanes.py bcrypt-pbkdf
  lanes.py status

The commands of Breenix are Wonderland's. userland/ and libs/libvt lead to build/wonderland,
this checkout's own worktree of the Wonderland repository beside the main Breenix checkout (or
at $WONDERLAND). W is what to put there: a commit or a branch, or the path of a checkout, whose
commit it takes. It is main by default.

The program bcrypt-pbkdf has a repository of its own too. bcrypt-pbkdf.toml names the commit that
build/bcrypt-pbkdf holds, from a clone beside the main Breenix checkout, or else from the network.
"""
import argparse
import datetime
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
DIRECTORY = Path(os.environ.get('BREENIX_LANES_DIR') or Path.home() / 'Library/Caches/breenix-lanes')
LANES = range(1, 7)


def git(directory, *args, held=()):
    """Run git. `held` is the lock of the lane it works in, which git then has too."""
    return subprocess.run(['git', '-C', directory, *args], check=True, stdout=subprocess.PIPE, text=True,
                          pass_fds=held).stdout.strip()


def beside(root, name='wonderland'):
    """The repository `name` beside the main checkout that `root` is a worktree or a clone of."""
    main = Path(git(root, 'rev-parse', '--path-format=absolute', '--git-common-dir')).parent
    repo = main.parent / name
    origin = subprocess.run(['git', '-C', root, 'config', 'remote.origin.url'], stdout=subprocess.PIPE,
                            text=True).stdout.strip()
    return beside(origin, name) if not repo.exists() and Path(origin).is_absolute() else repo


def wonderland(root, name='main', held=()):
    """Put Wonderland's commit `name` in build/wonderland of the Breenix checkout `root`."""
    repo = Path(os.environ.get('WONDERLAND') or beside(root)).resolve()
    if not repo.exists():
        sys.exit(f'lanes: no Wonderland at {repo}. Put it there, or set WONDERLAND to its checkout: '
                 'git clone https://github.com/ryanbreen/wonderland')
    if not name:
        sys.exit('lanes: an empty name is no commit, branch, or path of Wonderland')
    source = repo
    if Path(name).is_dir():
        if git(name, 'status', '--porcelain'):
            sys.exit(f'lanes: {name} has uncommitted changes. Commit them, so that a machine can say what it runs')
        source, name = Path(name).resolve(), 'HEAD'
    commit = git(source, 'rev-parse', '--verify', f'{name}^{{commit}}')
    folder = Path(root, 'build/wonderland')
    # Another clone, the one named or the one at $WONDERLAND now, has commits that the folder's own does not.
    store = folder if folder.exists() else repo
    if subprocess.run(['git', '-C', store, 'cat-file', '-e', f'{commit}^{{commit}}'],
                      stderr=subprocess.DEVNULL).returncode:
        git(store, 'fetch', '--quiet', '--no-write-fetch-head', source, commit)
    placeholder = folder / 'libs/libbreenix'
    if not folder.exists():
        git(repo, 'worktree', 'prune')
        git(repo, 'worktree', 'add', '--quiet', '--detach', folder, commit, held=held)
    elif git(folder, 'rev-parse', 'HEAD') != commit:
        # Put back what is changed below, and the file to which Cargo adds libbreenix's libraries.
        if placeholder.is_symlink():
            placeholder.unlink()
        git(folder, 'restore', 'libs/libbreenix', 'userland/Cargo.lock', held=held)
        # As with a lane, each file that does not differ keeps its time, so Cargo finds it unchanged.
        git(folder, 'switch', '--quiet', '--detach', commit, held=held)
    # Cargo finds Breenix's libbreenix beside the link userland, but rustc follows that link.
    if not placeholder.is_symlink():
        shutil.rmtree(placeholder)
        placeholder.symlink_to('../../../libs/libbreenix')
    link, seen = Path(root, 'userland'), folder / '.git'
    if link.lstat().st_mtime > seen.stat().st_mtime:
        # A commit from before the link was here since, and Cargo built other files at these paths.
        for path in git(folder, 'ls-files', '-z').strip('\0').split('\0'):
            os.utime(folder / path, follow_symlinks=False)
        os.utime(seen)
    return commit


def bcrypt_pbkdf(root, held=()):
    """Put the pinned commit of bcrypt-pbkdf in build/bcrypt-pbkdf of the Breenix checkout `root`."""
    # Not tomllib: the SDK's build comes here too, and its Python can be 3.9.
    pin = dict(re.findall(r'^(\w+) = "(.*)"$', Path(root, 'bcrypt-pbkdf.toml').read_text(), re.MULTILINE))
    commit, folder, clone = pin['commit'], Path(root, 'build/bcrypt-pbkdf'), beside(root, 'bcrypt-pbkdf')
    if not (folder / '.git').exists():
        folder.parent.mkdir(exist_ok=True)
        source = clone if clone.exists() else pin['repo']
        subprocess.run(['git', 'clone', '--quiet', '--no-checkout', source, folder], check=True, pass_fds=held)
    elif git(folder, 'rev-parse', 'HEAD') == commit:
        return commit
    if subprocess.run(['git', '-C', folder, 'cat-file', '-e', f'{commit}^{{commit}}'],
                      stderr=subprocess.DEVNULL).returncode:
        git(folder, 'fetch', '--quiet', pin['repo'], commit, held=held)
    git(folder, 'switch', '--quiet', '--detach', commit, held=held)
    return commit


def lock(number):
    """This lane's lock, or None while another task has it."""
    handle = (DIRECTORY / f'lane-{number}.lock').open('a')
    try:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return handle
    except BlockingIOError:
        handle.close()


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def update(change=lambda state: None):
    """Change status.json, and drop from it the tasks that ended without saying so."""
    path = DIRECTORY / 'status.json'
    with (DIRECTORY / 'status.lock').open('a') as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        state = json.loads(path.read_text()) if path.exists() else {
            'lanes': [{'lane': number, 'task': None, 'branch': None, 'since': None} for number in LANES], 'waiting': []}
        change(state)
        for lane in state['lanes']:
            if lane['task'] and (free := lock(lane['lane'])):
                free.close()
                lane.update(task=None, branch=None, since=now())
        state['waiting'] = [entry for entry in state['waiting'] if alive(entry['pid'])]
        temporary = path.with_suffix('.tmp')
        temporary.write_text(json.dumps(state, indent=1) + '\n')
        temporary.replace(path)
        return state


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec='seconds')


def take(task):
    """Lock the first free lane without uncommitted work. Try until there is one."""
    waiting = {'task': task, 'since': now(), 'pid': os.getpid()}
    while True:
        for number in LANES:
            if handle := lock(number):
                folder = DIRECTORY / f'lane-{number}'
                if not (folder.exists() and git(folder, 'status', '--porcelain', held=[handle.fileno()])):
                    return number, folder, handle
                print(f'lanes: passing over {folder}, which has uncommitted work', file=sys.stderr)
                handle.close()
        print('lanes: waiting for a free lane', file=sys.stderr, flush=True)
        update(lambda state: waiting in state['waiting'] or state['waiting'].append(waiting))
        time.sleep(5)


def run(task, branch, commit, name, command):
    where = [branch] if branch else ['--detach', git(ROOT, 'rev-parse', '--verify', f'{commit}^{{commit}}')]
    # Python would kill the step that Ctrl-C interrupts, but not what that step started.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    number, folder, handle = take(task)
    # Each step has the lock too, so the lane stays taken if only this process is killed.
    held = [handle.fileno()]

    def taken(state):
        state['lanes'][number - 1].update(task=task, branch=branch, since=now())
        state['waiting'] = [entry for entry in state['waiting'] if entry['pid'] != os.getpid()]
    busy = sum(lane['task'] is not None for lane in update(taken)['lanes'])
    jobs = min(12, max(4, os.cpu_count() // busy))
    try:
        if not folder.exists():
            git(ROOT, 'worktree', 'add', '--quiet', '--lock', '--detach', folder, held=held)
        # git switch leaves alone each file that does not differ, so Cargo finds it unchanged.
        git(folder, 'switch', '--quiet', *where, held=held)
        os.setpriority(os.PRIO_PROCESS, 0, max(15, os.getpriority(os.PRIO_PROCESS, 0)))
        # git does not hold the pinned Rust library. An unchanged pin leaves its files alone.
        subprocess.run([folder / 'scripts/rust-fork.sh', 'sync'], check=True, stdout=sys.stderr, pass_fds=held)
        if (folder / 'userland').is_symlink():
            print(f'lanes: Wonderland {wonderland(folder, name, held)}', file=sys.stderr)
        environment = {name: value for name, value in os.environ.items() if name not in (
            'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR', 'BREENIX_RUST_FORK_LIBRARY')}
        with subprocess.Popen(command, cwd=folder, env={**environment, 'CARGO_BUILD_JOBS': str(jobs)},
                              pass_fds=held) as child:
            for name in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
                signal.signal(name, lambda received, _: child.send_signal(received))
            status = child.wait()
        if branch and not git(folder, 'status', '--porcelain', held=held):
            git(folder, 'switch', '--quiet', '--detach', held=held)  # Only one checkout can have a branch.
        return status if status >= 0 else 128 - status
    finally:
        handle.close()
        update()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    actions = parser.add_subparsers(dest='action', required=True)
    actions.add_parser('status')
    action = actions.add_parser('run')
    action.add_argument('--task', required=True)
    where = action.add_mutually_exclusive_group(required=True)
    where.add_argument('--branch')
    where.add_argument('--commit')
    action.add_argument('--wonderland', default='main', metavar='W')
    action.add_argument('command', nargs='+')
    action = actions.add_parser('wonderland')
    action.add_argument('name', nargs='?', default='main', metavar='W')
    actions.add_parser('bcrypt-pbkdf')
    options = parser.parse_args()
    if options.action == 'wonderland':
        print(wonderland(ROOT, options.name))
        return 0
    if options.action == 'bcrypt-pbkdf':
        print(bcrypt_pbkdf(ROOT))
        return 0
    DIRECTORY.mkdir(parents=True, exist_ok=True)
    if options.action == 'status':
        print(json.dumps(update(), indent=1))
        return 0
    return run(options.task, options.branch, options.commit, options.wonderland, options.command)


if __name__ == '__main__':
    try:
        sys.exit(main())
    except subprocess.CalledProcessError as error:
        sys.exit(f'lanes: {error}')
