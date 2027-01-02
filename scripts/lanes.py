#!/usr/bin/env python3
"""Six permanent folders to build in, whose target folders stay warm (docs/lanes.md).

  lanes.py run --task WORDS (--branch NAME | --commit REF) [--wonderland W] [--guskit W] [--breengel W] -- COMMAND...
  lanes.py wonderland [W]
  lanes.py guskit [W]
  lanes.py breengel [W]
  lanes.py named [--place]
  lanes.py bcrypt-pbkdf
  lanes.py yescrypt-hash
  lanes.py status

The commands of Breenix are Wonderland's. userland/ and libs/libvt lead to build/wonderland,
this checkout's own worktree of the Wonderland repository beside the main Breenix checkout (or
at $WONDERLAND). W is what to put there: a commit or a branch, or the path of a checkout, whose
commit it takes. It is main by default. Gus Kit is a repository of its own too: guskit leads to
build/guskit, from the repository beside the main checkout or at $GUSKIT.

The libraries that draw are BreenGL's: breengel, and through it a link of libs/ for each of them,
leads to build/breengel, from the repository beside the main checkout or at $BREENGEL. The kernel
takes its check of drawing commands from there too, so breengel.toml names the commit that W is by
default. `named` fails, and says why in one line, when build/breengel is another commit or has changes:
what is built then is not what a commit of Breenix says. A version says -dirty then, and a tool that
makes something for a commit refuses. With --place it first puts the named commit there, if the one that
was named before is there without changes.

The programs bcrypt-pbkdf and yescrypt-hash have repositories of their own too. bcrypt-pbkdf.toml names
the commit that build/bcrypt-pbkdf holds, from a clone beside the main Breenix checkout, or else from
the network, and yescrypt-hash.toml that of build/yescrypt-hash.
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
# The repositories whose programs Breenix builds: each one's name, and the link here that leads to it.
LINKS = {'wonderland': 'userland', 'guskit': 'guskit', 'breengel': 'breengel'}
TITLES = {'wonderland': 'Wonderland', 'guskit': 'Gus Kit', 'breengel': 'BreenGL'}
# In build/breengel, the commit that is there because breengel.toml named it, and not because somebody asked for it.
NAMED = 'refs/worktree/breenix-named'
# The programs with a repository of their own, each at the commit that its .toml names.
APART = ('bcrypt-pbkdf', 'yescrypt-hash')


def git(directory, *args, held=()):
    """Run git. `held` is the lock of the lane it works in, which git then has too."""
    return subprocess.run(['git', '-C', directory, *args], check=True, stdout=subprocess.PIPE, text=True,
                          pass_fds=held).stdout.strip()


def beside(root, repository):
    """The repository of that name beside the main checkout that `root` is a worktree or a clone of."""
    main = Path(git(root, 'rev-parse', '--path-format=absolute', '--git-common-dir')).parent
    repo = main.parent / repository
    origin = subprocess.run(['git', '-C', root, 'config', 'remote.origin.url'], stdout=subprocess.PIPE,
                            text=True).stdout.strip()
    return beside(origin, repository) if not repo.exists() and Path(origin).is_absolute() else repo


def pin(root, name):
    """What `name`.toml says: a repository on the network, and the commit of it that this Breenix takes."""
    path = Path(root, f'{name}.toml')
    # Not tomllib: the SDK's build comes here too, and its Python can be 3.9.
    return dict(re.findall(r'^(\w+) = "(.*)"$', path.read_text(), re.MULTILINE)) if path.exists() else {}


def lacks(store, commit):
    """Whether a git directory is without a commit."""
    return subprocess.run(['git', '-C', store, 'cat-file', '-e', f'{commit}^{{commit}}'],
                          stderr=subprocess.DEVNULL).returncode != 0


def changed(folder, held=()):
    """Whether a checkout has files that are not in its commit."""
    return bool(git(folder, '--no-optional-locks', 'status', '--porcelain', '--untracked-files=normal', held=held))


def unnamed(root, put=False):
    """Why the BreenGL of the Breenix checkout `root` is not the commit that its breengel.toml names, or None if it is.
    With `put` that commit is put there first, but not over changes, and not over a commit that somebody asked for."""
    folder, commit = Path(root, 'build/breengel'), pin(root, 'breengel').get('commit')
    if not Path(root, LINKS['breengel']).is_symlink():
        return None  # A Breenix with a BreenGL of its own, or a copy of the sources without git.
    if put and not folder.exists():
        place(root, 'breengel')
    if not folder.exists():
        return f'there is no BreenGL at {folder} (scripts/lanes.py breengel puts it there)'
    has = git(folder, 'rev-parse', 'HEAD')
    if changed(folder):
        return f'{folder} has changes that are in no commit of BreenGL'
    if put and has != commit and has == git(folder, 'for-each-ref', '--format=%(objectname)', NAMED):
        has = place(root, 'breengel')
    if has != commit:
        return f'BreenGL is at {has}, and breengel.toml names {commit} (scripts/lanes.py breengel puts that one there)'


def place(root, repository, name=None, held=()):
    """Put the commit `name` of one of LINKS in build/ of the Breenix checkout `root`, or else the one that a .toml
    names, or else main."""
    title, variable, pinned = TITLES[repository], repository.upper(), pin(root, repository)
    if name is None:
        name = pinned.get('commit', 'main')
    repo = Path(os.environ.get(variable) or beside(root, repository)).resolve()
    if not repo.exists():
        sys.exit(f'lanes: no {title} at {repo}. Put it there, or set {variable} to its checkout: '
                 f'git clone https://github.com/ryanbreen/{repository}')
    if not name:
        sys.exit(f'lanes: an empty name is no commit, branch, or path of {title}')
    source = repo
    if Path(name).is_dir():
        if git(name, 'status', '--porcelain'):
            sys.exit(f'lanes: {name} has uncommitted changes. Commit them, so that a machine can say what it runs')
        source, name = Path(name).resolve(), 'HEAD'
    if name == pinned.get('commit'):
        commit, source = name, pinned['repo'] if lacks(repo, name) else repo
    else:
        commit = git(source, 'rev-parse', '--verify', f'{name}^{{commit}}')
    folder = Path(root, 'build', repository)
    if repository == 'breengel' and folder.exists() and changed(folder, held):
        # git switch would take them along.
        sys.exit(f'lanes: {folder} has changes that are in no commit of BreenGL. Commit them to its repository and name '
                 'that commit, or remove them')
    # Another clone, the one named or the one in the environment now, has commits that the folder's own does not.
    store = folder if folder.exists() else repo
    if lacks(store, commit):
        git(store, 'fetch', '--quiet', '--no-write-fetch-head', source, commit)
    placeholder = folder / 'libs/libbreenix'
    if not folder.exists():
        git(repo, 'worktree', 'prune')
        git(repo, 'worktree', 'add', '--quiet', '--detach', folder, commit, held=held)
    elif git(folder, 'rev-parse', 'HEAD') != commit:
        if repository == 'wonderland':
            # Put back what is changed below, and the file to which Cargo adds libbreenix's libraries.
            if placeholder.is_symlink():
                placeholder.unlink()
            git(folder, 'restore', 'libs/libbreenix', 'userland/Cargo.lock', held=held)
        # As with a lane, each file that does not differ keeps its time, so Cargo finds it unchanged.
        git(folder, 'switch', '--quiet', '--detach', commit, held=held)
    if repository == 'breengel':
        git(folder, 'update-ref', *([NAMED, commit] if commit == pinned.get('commit') else ['-d', NAMED]), held=held)
    # Cargo finds Breenix's libbreenix beside the link userland, but rustc follows that link.
    if repository == 'wonderland' and not placeholder.is_symlink():
        shutil.rmtree(placeholder)
        placeholder.symlink_to('../../../libs/libbreenix')
    link, seen = Path(root, LINKS[repository]), folder / '.git'
    if link.lstat().st_mtime > seen.stat().st_mtime:
        # A commit from before the link was here since, and Cargo built other files at these paths.
        for path in git(folder, 'ls-files', '-z').strip('\0').split('\0'):
            os.utime(folder / path, follow_symlinks=False)
        os.utime(seen)
    return commit


def pinned(root, name, held=()):
    """Put the pinned commit of `name`, one of APART, in build/ of the Breenix checkout `root`."""
    (repo, commit), folder, clone = map(pin(root, name).get, ('repo', 'commit')), Path(root, 'build', name), beside(root, name)
    new = not (folder / '.git').exists()
    if new:
        folder.parent.mkdir(exist_ok=True)
        source = clone if clone.exists() else repo
        subprocess.run(['git', 'clone', '--quiet', '--no-checkout', source, folder], check=True, pass_fds=held)
    if new or git(folder, 'rev-parse', 'HEAD') != commit:
        if lacks(folder, commit):
            git(folder, 'fetch', '--quiet', repo, commit, held=held)
        git(folder, 'switch', '--quiet', '--detach', commit, held=held)
    # git switch takes local changes along, so only now is it known what the folder holds.
    if git(folder, 'status', '--porcelain', '--untracked-files=normal', held=held):
        sys.exit(f'lanes: {folder} has changes that are not in the commit that {name}.toml names. '
                 'Commit them to its repository and name that commit, or remove them')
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
                # The links of libs/ lead to BreenGL, so work on it ends up there, and Breenix's git does not see it.
                work = [place for place in (folder, folder / 'build/breengel')
                        if place.exists() and changed(place, [handle.fileno()])]
                if not work:
                    return number, folder, handle
                print(f'lanes: passing over {work[0]}, which has uncommitted work', file=sys.stderr)
                handle.close()
        print('lanes: waiting for a free lane', file=sys.stderr, flush=True)
        update(lambda state: waiting in state['waiting'] or state['waiting'].append(waiting))
        time.sleep(5)


def run(task, branch, commit, names, command):
    where = [branch] if branch else ['--detach', git(ROOT, 'rev-parse', '--verify', f'{commit}^{{commit}}')]
    # Python would kill the step that Ctrl-C interrupts, but not what that step started.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    number, folder, handle = take(task)
    # Each step has the lock too, so the lane stays taken if only this process is killed.
    held = [handle.fileno()]

    def taken(state):
        state['lanes'][number - 1].update(task=task, branch=branch, since=now())
        state['waiting'] = [entry for entry in state['waiting'] if entry['pid'] != os.getpid()]
    update(taken)
    try:
        if not folder.exists():
            git(ROOT, 'worktree', 'add', '--quiet', '--lock', '--detach', folder, held=held)
        # git switch leaves alone each file that does not differ, so Cargo finds it unchanged.
        git(folder, 'switch', '--quiet', *where, held=held)
        # git does not hold the pinned Rust library. An unchanged pin leaves its files alone.
        subprocess.run([folder / 'scripts/rust-fork.sh', 'sync'], check=True, stdout=sys.stderr, pass_fds=held)
        for repository, name in names.items():
            if (folder / LINKS[repository]).is_symlink():
                commit = place(folder, repository, name, held)
                print(f'lanes: {TITLES[repository]} {commit}', file=sys.stderr)
            elif name is not None:
                sys.exit(f'lanes: this Breenix has a {TITLES[repository]} of its own, so it cannot take {name}')
        environment = {name: value for name, value in os.environ.items() if name not in (
            'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR', 'BREENIX_RUST_FORK_LIBRARY')}
        with subprocess.Popen(command, cwd=folder, env=environment, pass_fds=held) as child:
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
    for repository in LINKS:
        action.add_argument(f'--{repository}', metavar='W')
    action.add_argument('command', nargs='+')
    for repository in LINKS:
        action = actions.add_parser(repository)
        action.add_argument('name', nargs='?', metavar='W')
    for name in APART:
        actions.add_parser(name)
    actions.add_parser('named').add_argument('--place', action='store_true')
    options = parser.parse_args()
    if options.action in LINKS:
        print(place(ROOT, options.action, options.name))
        return 0
    if options.action == 'named':
        why = unnamed(ROOT, options.place)
        return why and f'lanes: {why}'
    if options.action in APART:
        print(pinned(ROOT, options.action))
        return 0
    DIRECTORY.mkdir(parents=True, exist_ok=True)
    if options.action == 'status':
        print(json.dumps(update(), indent=1))
        return 0
    names = {repository: getattr(options, repository) for repository in LINKS}
    return run(options.task, options.branch, options.commit, names, options.command)


if __name__ == '__main__':
    try:
        sys.exit(main())
    except subprocess.CalledProcessError as error:
        sys.exit(f'lanes: {error}')
